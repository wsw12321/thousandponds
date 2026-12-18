#requires -Version 7.2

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
Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public static class AppWindow {
    delegate bool Callback(IntPtr hwnd, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(Callback fn, IntPtr data);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, ExactSpelling=true)] static extern int GetWindowTextW(IntPtr hwnd, StringBuilder title, int count);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);

    // Includes hidden windows and excludes the single-instance message sink.
    public static IntPtr Find(int process, string title) {
        IntPtr match = IntPtr.Zero;
        EnumWindows((hwnd, _) => {
            uint id;
            GetWindowThreadProcessId(hwnd, out id);
            if (id != process) return true;
            var text = new StringBuilder(256);
            GetWindowTextW(hwnd, text, text.Capacity);
            if (!text.ToString().StartsWith(title, StringComparison.Ordinal)) return true;
            match = hwnd;
            return false;
        }, IntPtr.Zero);
        return match;
    }

    public static bool Close(int process, string title, IntPtr hwnd) {
        return hwnd != IntPtr.Zero && Find(process, title) == hwnd
            && PostMessageW(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
'@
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

function Test-WebView([string]$action) {
    node "$PSScriptRoot/../desktop/tests/windows-webview.mjs" $port $action
    if ($LASTEXITCODE) { throw "Installed WebView2 failed $action" }
}

function Show-ExistingWindow {
    $second = Start-Process -FilePath $exe -PassThru
    if (!$second.WaitForExit(15000)) {
        $second.Kill()
        throw 'Second instance did not hand off to the primary process.'
    }
    if ($second.ExitCode -ne 0) { throw 'Second instance failed.' }
    try {
        $null = Wait-Check 'same main window visible' {
            [AppWindow]::Find($app.Id, $product) -eq $hwnd -and [AppWindow]::IsWindowVisible($hwnd)
        }
    } catch {
        $now = [AppWindow]::Find($app.Id, $product)
        Write-Host "Original HWND=$hwnd visible=$([AppWindow]::IsWindowVisible($hwnd)), found=$now"
        throw
    }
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
$pins = Get-Content -LiteralPath "$PSScriptRoot/codex.json" -Raw | ConvertFrom-Json -AsHashtable
$files = $pins.notices
$files['codex.exe'] = $pins.platforms['win32-x64'].sha256
foreach ($name in $files.Keys) {
    $path = Join-Path $install "codex-agent\$name"
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $files[$name]) {
        throw "Unexpected bundled Codex file: $name"
    }
}
Write-Host 'PASS  Bundled Codex program and license files'
try {
    $start = [Diagnostics.ProcessStartInfo]::new($exe)
    $start.UseShellExecute = $false
    $start.ArgumentList.Add('--background')
    # Microsoft WebView2 test interface, only in this empty disposable profile.
    # Use a free loopback port and pass the flag to this child only.
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    $start.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$port"
    $app = [Diagnostics.Process]::Start($start)
    $null = Wait-Check 'SQLite startup' { Test-Path -LiteralPath $db -PathType Leaf }
    $hwnd = Wait-Check 'primary hidden window created' {
        $handle = [AppWindow]::Find($app.Id, $product)
        if ($handle -ne [IntPtr]::Zero) { return $handle }
    }
    Write-Host 'PASS  SQLite startup and creation of main window'
    $null = Wait-Check 'installed WebView2 startup' {
        try {
            $tabs = Invoke-RestMethod -Uri "http://127.0.0.1:$port/json/list" -NoProxy -TimeoutSec 2
            $tabs | Where-Object { $_.url -in @('http://tauri.localhost/', 'http://tauri.localhost/index.html') }
        } catch { return }
    }
    $app.Refresh()
    if ($app.HasExited -or [AppWindow]::IsWindowVisible($hwnd)) {
        throw 'Background startup must stay alive without a visible window.'
    }

    Show-ExistingWindow
    Test-WebView consent
    Write-Host 'PASS  Background startup, foreground handoff, WebView2, React, IPC and CLI consent gate'

    foreach ($enabled in @($true, $false, $true)) {
        if ($enabled) { Test-WebView enable } else { Test-WebView disable }
        $null = Wait-Check 'current-user startup setting' {
            $value = Get-StartupCommand HKEY_CURRENT_USER
            if ($enabled) { $value -eq ('"' + $exe + '" --background') } else { $null -eq $value }
        }
        if ($null -ne (Get-StartupCommand HKEY_LOCAL_MACHINE)) { throw 'Unexpected machine startup entry.' }
    }
    Write-Host 'PASS  Per-user login setting enabled, disabled and re-enabled'

    if (![AppWindow]::Close($app.Id, $product, $hwnd)) { throw 'Cannot close the test window' }
    $null = Wait-Check 'window hidden while worker stays alive' {
        ![AppWindow]::IsWindowVisible($hwnd)
    }
    Show-ExistingWindow
    Test-WebView restored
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
