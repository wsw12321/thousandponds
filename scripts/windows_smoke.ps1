#requires -Version 7.2
using namespace System.Windows.Automation

# Only for a disposable, clean x64 Windows desktop with Node 24. The test leaves
# the synthetic data directory in place to verify normal uninstall behavior.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Installer,
    [switch] $ConfirmDisposable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$ConfirmDisposable -or !$IsWindows -or ![Environment]::Is64BitProcess) {
    throw 'Use -ConfirmDisposable only on a fresh disposable Windows x64 desktop.'
}
Add-Type -AssemblyName UIAutomationTypes, UIAutomationClient
$setup = Get-Item -LiteralPath $Installer
if ($setup.Name -notlike '*-setup.exe' -or $setup.PSIsContainer) {
    throw 'Expected the x64 NSIS setup executable from this build.'
}
$local = [Environment]::GetFolderPath('LocalApplicationData')
$product = '千潭阁'
$id = 'com.water555.thousandponds'
$install = Join-Path $local $product
$exe = Join-Path $install 'thousandponds.exe'
$uninstaller = Join-Path $install 'uninstall.exe'
$data = Join-Path $local $id
$db = Join-Path $data 'local-v1\thousandponds.sqlite3'
$regBase = 'Software\Microsoft\Windows\CurrentVersion'
$registration = "HKCU:\$regBase\Uninstall\$product"

function Get-StartupCommand([string] $hive) {
    [Microsoft.Win32.Registry]::GetValue("$hive\$regBase\Run", $product, $null)
}

foreach ($path in @($install, $data, (Join-Path $env:APPDATA $id), $registration,
        "HKLM:\$regBase\Uninstall\$product", "HKCU:\Software\water555\$product",
        (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) "$product.lnk"),
        (Join-Path ([Environment]::GetFolderPath('Programs')) "$product.lnk"))) {
    if (Test-Path -LiteralPath $path) { throw 'Existing application state. Use a fresh disposable user.' }
}
if ($null -ne (Get-StartupCommand HKEY_CURRENT_USER) -or
    $null -ne (Get-StartupCommand HKEY_LOCAL_MACHINE) -or
    (Get-Process -Name thousandponds -ErrorAction SilentlyContinue)) {
    throw 'Startup entry or application already present. No changes made.'
}

function Wait-Check([string] $what, [scriptblock] $test, [int] $seconds = 30) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($null -ne $app -and $app.HasExited) { throw "Application exited while checking $what" }
        $result = & $test
        if ($result) { return $result }
        Start-Sleep -Milliseconds 250
    } while ($watch.Elapsed.TotalSeconds -lt $seconds)
    throw "Timed out waiting for $what"
}

function Get-VisibleWindow {
    # The single-instance plugin also has a WS_VISIBLE zero-size event window.
    # Process.MainWindowHandle can pick it instead of the actual WebView host.
    $condition = [PropertyCondition]::new([AutomationElement]::ProcessIdProperty, [int]$app.Id)
    $windows = [AutomationElement]::RootElement.FindAll([TreeScope]::Children, $condition)
    foreach ($window in $windows) {
        if ($window.Current.Name -like "$product*" -and !$window.Current.IsOffscreen -and
            $window.Current.BoundingRectangle.Width -gt 0) { return $window }
    }
}

function Wait-Button([string] $name) {
    $match = [AndCondition]::new(
        [PropertyCondition]::new([AutomationElement]::ControlTypeProperty, [ControlType]::Button),
        [PropertyCondition]::new([AutomationElement]::NameProperty, $name)
    )
    Wait-Check "visible application button $name" {
        try {
            # Scope every action to this exact process window, never the desktop.
            $window = Get-VisibleWindow
            if (!$window) { return }
            $button = $window.FindFirst([TreeScope]::Descendants, $match)
            if (!$button) { return }
            if (!$button.Current.IsOffscreen) { return $button }
            $scroll = $null
            if ($button.TryGetCurrentPattern([ScrollItemPattern]::Pattern, [ref]$scroll)) {
                $scroll.ScrollIntoView()
            }
        } catch [ElementNotAvailableException] {
            # The WebView may replace its document between queries.
        }
    }
}

function Invoke-Button([string] $name) {
    $button = Wait-Button $name
    if (!$button.Current.IsEnabled) { throw "Button disabled unexpectedly $name" }
    $button.GetCurrentPattern([InvokePattern]::Pattern).Invoke()
}

function Show-ExistingWindow {
    $second = Start-Process -FilePath $exe -PassThru
    if (!$second.WaitForExit(15000)) {
        $second.Kill()
        throw 'Second instance did not hand off to the primary process.'
    }
    if ($second.ExitCode -ne 0) { throw 'Second instance failed.' }
    $null = Wait-Button '交互式 CLI'
}

function Invoke-Setup([string] $program) {
    $proc = Start-Process -FilePath $program -ArgumentList '/S' -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "NSIS exited with code $($proc.ExitCode)" }
}

$app = $null
Invoke-Setup $setup.FullName
$entry = Get-ItemProperty -LiteralPath $registration
if ($entry.InstallLocation.Trim('"') -ne $install -or $entry.UninstallString.Trim('"') -ne $uninstaller -or
    !(Test-Path -LiteralPath $exe -PathType Leaf) -or !(Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
    throw 'Unexpected NSIS installation layout or registration.'
}
Write-Host 'PASS  Current-user NSIS installation and registration'
try {
    $start = [Diagnostics.ProcessStartInfo]::new($exe)
    $start.UseShellExecute = $false
    $start.ArgumentList.Add('--background')
    # Enable the WebView2 accessibility tree even without a screen reader.
    $start.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = '--force-renderer-accessibility'
    $app = [Diagnostics.Process]::Start($start)
    $null = Wait-Check 'SQLite startup' { Test-Path -LiteralPath $db -PathType Leaf }
    Start-Sleep -Seconds 2
    $app.Refresh()
    if ($app.HasExited -or (Get-VisibleWindow)) {
        throw 'Background startup must stay alive without a visible window.'
    }

    Show-ExistingWindow
    Invoke-Button '交互式 CLI'
    if ((Wait-Button '选择项目目录').Current.IsEnabled) { throw 'Missing user approval gate.' }
    Invoke-Button '取消'
    Write-Host 'PASS  Background startup, foreground handoff, WebView2, React, IPC and CLI consent gate'

    foreach ($enabled in @($true, $false, $true)) {
        Invoke-Button '运行设置'
        if ($enabled) { Invoke-Button '开启登录时启动' } else { Invoke-Button '关闭登录时启动' }
        $null = Wait-Check 'current-user startup setting' {
            $value = Get-StartupCommand HKEY_CURRENT_USER
            if ($enabled) { $value -eq ('"' + $exe + '" --background') } else { $null -eq $value }
        }
        if ($null -ne (Get-StartupCommand HKEY_LOCAL_MACHINE)) { throw 'Unexpected machine startup entry.' }
        $null = Wait-Button '交互式 CLI'
    }
    Write-Host 'PASS  Per-user login setting enabled, disabled and re-enabled'

    (Get-VisibleWindow).GetCurrentPattern([WindowPattern]::Pattern).Close()
    $null = Wait-Check 'window hidden while worker stays alive' {
        !(Get-VisibleWindow)
    }
    Show-ExistingWindow
    Write-Host 'PASS  Close-to-background and single-instance restore'

    # Read only the fresh application database. No credential or task contents.
    @'
import { DatabaseSync } from "node:sqlite";
const db = new DatabaseSync(process.argv[2], { readOnly: true });
if (db.prepare("PRAGMA quick_check").get().quick_check !== "ok") throw Error("SQLite integrity");
for (const table of ["assistants", "services", "tasks", "memories"]) {
  if (db.prepare("SELECT count(*) AS n FROM " + table).get().n !== 0) throw Error("Unexpected records");
}
db.close();
'@ | node --input-type=module - $db
    if ($LASTEXITCODE -ne 0) { throw 'SQLite smoke failed.' }
    Write-Host 'PASS  SQLite integrity, expected schema and zero side effects'
} finally {
    # Closing only hides the window. Stop exactly our own test process before
    # uninstall. A real tray-menu exit and sign-in still require a manual test.
    if ($null -ne $app -and !$app.HasExited) {
        $app.Kill()
        if (!$app.WaitForExit(10000)) { throw 'Test application did not stop.' }
    }
    $app = $null
    Invoke-Setup $uninstaller
    $null = Wait-Check 'uninstall and startup cleanup' {
        !(Test-Path -LiteralPath $registration) -and !(Test-Path -LiteralPath $exe) -and
            !(Test-Path -LiteralPath $uninstaller) -and $null -eq (Get-StartupCommand HKEY_CURRENT_USER)
    }
    if (!(Test-Path -LiteralPath $db -PathType Leaf)) { throw 'Default uninstall removed user data.' }
    Write-Host 'PASS  Uninstall removed app and startup entry, preserving user data'
}
