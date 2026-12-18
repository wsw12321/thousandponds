#requires -Version 7.2
# Run after the ordinary Windows desktop smoke, on the same empty disposable VM.
[CmdletBinding()]
param([switch] $ConfirmDisposable)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$ConfirmDisposable -or !$IsWindows -or ![Environment]::Is64BitProcess -or
    $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Use -ConfirmDisposable only on a fresh GitHub-hosted Windows x64 test runner.'
}

$local = [Environment]::GetFolderPath('LocalApplicationData')
$install = Join-Path $local '千潭阁'
$exe = Join-Path $install 'thousandponds.exe'
$uninstall = Join-Path $install 'uninstall.exe'
$data = Join-Path $local 'com.water555.thousandponds'
$state = Join-Path $data 'local-v1'
$feed = Join-Path $data 'update-fixture'
$preview = Join-Path $feed 'preview'
$key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\千潭阁'
$registration = "HKCU:\$key"
$target = '0.1.1-preview.1'
if ($env:LOCALAPPDATA -ne $local -or !(Test-Path -LiteralPath $env:CARGO_TARGET_DIR -PathType Container)) {
    throw 'Expected the original runner environment and Cargo build directory.'
}
foreach ($path in @($install, $state, $feed, $registration, "HKLM:\$key")) {
    if (Test-Path -LiteralPath $path) { throw 'Existing test or installed application state.' }
}
if (Get-Process -Name thousandponds -ErrorAction SilentlyContinue) { throw 'Application already running.' }

# Query only TokenElevation. Never duplicate a token or enable privileges.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class UpdateElevation {
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool GetTokenInformation(IntPtr token, int info, out int value, int bytes, out int used);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);

    public static bool Elevated(IntPtr process) {
        if (!OpenProcessToken(process, 8, out var token)) throw new Win32Exception();
        try {
            if (!GetTokenInformation(token, 20, out var value, 4, out _)) throw new Win32Exception();
            return value != 0;
        } finally { CloseHandle(token); }
    }
}
'@

function Wait-Result([string]$label, [scriptblock]$predicate, [int]$seconds = 30) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $predicate
        if ($result) { return $result }
        Start-Sleep -Milliseconds 300
    } while ($timer.Elapsed.TotalSeconds -lt $seconds)
    throw "Timed out waiting for $label"
}

function Get-InstalledProcess {
    $found = @(Get-Process -Name thousandponds -ErrorAction SilentlyContinue |
        Where-Object { !$_.HasExited -and $_.Path -eq $exe })
    if ($found.Count -gt 1) { throw 'Unexpected duplicate application.' }
    if ($found.Count -eq 1) { return $found[0] }
}

function Stop-InstalledProcess {
    $proc = Get-InstalledProcess
    if ($proc) {
        # Normal window close hides the app. Only stop this test installation.
        $proc.Kill()
        if (!$proc.WaitForExit(10000)) { throw 'Test process did not stop.' }
    }
}

function Invoke-Setup([string]$program) {
    $proc = Start-Process -FilePath $program -ArgumentList '/S' -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "NSIS failed with code $($proc.ExitCode)" }
}

function Get-InstalledVersion {
    [Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\$key", 'DisplayVersion', $null)
}

function Test-Document {
    try {
        $tabs = Invoke-RestMethod -Uri "http://127.0.0.1:$port/json/list" -NoProxy -TimeoutSec 2
        return @($tabs | Where-Object { $_.url -in @('http://tauri.localhost/', 'http://tauri.localhost/index.html') }).Count -eq 1
    } catch { return $false }
}

function Start-Desktop([bool]$preferRestricted) {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $script:port = $listener.LocalEndpoint.Port
    $listener.Stop()
    $argsForWebView = "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$port"
    $runas = Join-Path ([Environment]::SystemDirectory) 'runas.exe'
    # GitHub's Windows VM normally has UAC disabled. Request Basic User under
    # this same identity when offered. Never request an account or a password.
    if ($preferRestricted -and (Test-Path -LiteralPath $runas) -and
        ((& $runas /showtrustlevels 2>&1 | Out-String) -match '0x20000\b')) {
        $info = [Diagnostics.ProcessStartInfo]::new($runas)
        $info.UseShellExecute = $false
        $info.RedirectStandardInput = $true
        $info.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = $argsForWebView
        $info.ArgumentList.Add('/trustlevel:0x20000')
        $info.ArgumentList.Add('/env')
        $info.ArgumentList.Add('"' + $exe + '"')
        $launch = [Diagnostics.Process]::Start($info)
        $launch.StandardInput.Close()
        if (!$launch.WaitForExit(10000)) { $launch.Kill(); throw 'Restricted launcher stalled.' }
        if ($launch.ExitCode -eq 0) {
            try {
                $proc = Wait-Result 'restricted test process' { Get-InstalledProcess } 10
                $null = Wait-Result 'restricted WebView2' { Test-Document } 25
                return $proc
            } catch {
                Write-Warning 'Restricted process or WebView2 unavailable on this runner.'
                Stop-InstalledProcess
            }
        }
    }
    if ($preferRestricted) { Write-Warning 'Testing with the runner token. Standard-user coverage unavailable.' }
    $info = [Diagnostics.ProcessStartInfo]::new($exe)
    $info.UseShellExecute = $false
    $info.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = $argsForWebView
    $proc = [Diagnostics.Process]::Start($info)
    $null = Wait-Result 'installed WebView2 document' { Test-Document }
    return $proc
}

function Test-Settings([string]$action) {
    $result = node "$PSScriptRoot/../desktop/tests/windows-update.mjs" $port $action
    if ($LASTEXITCODE) { throw "Installed update UI failed $action" }
    if ($action -eq 'cross') {
        $marker = $result | Where-Object { $_ -match '^TEST-ID=[a-f0-9-]{36}$' }
        if (!$marker) { throw 'Missing synthetic assistant ID.' }
        $script:identity = $marker.Substring(8)
    }
    if ($action -notin @('upgrade', 'reopened')) {
        if ($app.HasExited -or (Get-InstalledVersion) -ne '0.1.0' -or
            (Get-FileHash -LiteralPath $exe).Hash -ne $initialHash) {
            throw 'Rejected update modified the installed host.'
        }
        Write-Host "PASS  Rejected $action without exiting or replacing the installed host"
    }
}

function Get-SyntheticRecord {
    $identity = @'
import { DatabaseSync } from "node:sqlite";
const db = new DatabaseSync(process.argv[2], { readOnly: true });
const rows = db.prepare("SELECT id, name FROM assistants").all();
if (db.prepare("PRAGMA quick_check").get().quick_check !== "ok" ||
    rows.length !== 1 || rows[0].name !== "升级验收 Windows" ||
    db.prepare("SELECT count(*) AS n FROM tasks").get().n !== 0 ||
    db.prepare("SELECT count(*) AS n FROM services").get().n !== 0) throw Error("Unexpected fixture state");
console.log(rows[0].id);
db.close();
'@ | node --input-type=module - (Join-Path $state 'thousandponds.sqlite3')
    if ($LASTEXITCODE -or !$identity) { throw 'Synthetic SQLite record check failed.' }
    return $identity
}

$elevated = [UpdateElevation]::Elevated([Diagnostics.Process]::GetCurrentProcess().Handle)
Write-Host "Runner TokenElevation=$elevated"
python -IB "$PSScriptRoot/windows_update_fixture.py"
if ($LASTEXITCODE) { throw 'Could not build and sign disposable local fixtures.' }
Invoke-Setup (Join-Path $feed '千潭阁_0.1.0_x64-setup.exe')
$entry = Get-ItemProperty -LiteralPath $registration
if ($entry.DisplayVersion -ne '0.1.0' -or $entry.InstallLocation.Trim('"') -ne $install -or
    $entry.UninstallString.Trim('"') -ne $uninstall) { throw 'Unexpected initial installation.' }
try {
    $initialHash = (Get-FileHash -LiteralPath $exe).Hash
    $app = Start-Desktop $elevated
    $appElevated = [UpdateElevation]::Elevated($app.Handle)
    Write-Host "Installed 0.1.0 TokenElevation=$appElevated"
    Test-Settings cross

    $manifest = Join-Path $preview 'windows-x86_64.json'
    $signed = [IO.File]::ReadAllBytes($manifest)
    try {
        [IO.File]::Copy((Join-Path $feed 'tampered.json'), $manifest, $true)
        Test-Settings manifest
        [IO.File]::Copy((Join-Path $feed 'wrong-signature.json'), $manifest, $true)
        Test-Settings signature
    } finally { [IO.File]::WriteAllBytes($manifest, $signed) }

    # Flip a single byte, retaining the original length and PE header.
    $package = Join-Path $preview "ThousandPonds_${target}_x64-setup.exe"
    $bytes = [IO.File]::ReadAllBytes($package)
    $offset = [int]($bytes.Length / 2)
    $original = $bytes[$offset]
    try {
        $bytes[$offset] = $original -bxor 1
        [IO.File]::WriteAllBytes($package, $bytes)
        Test-Settings installer
    } finally {
        $bytes[$offset] = $original
        [IO.File]::WriteAllBytes($package, $bytes)
    }

    # Hold the same share mode as an independent CLI. No CLI inputs or process.
    $lock = [IO.File]::Open((Join-Path $state 'terminal-update.lock'), 'OpenOrCreate', 'ReadWrite', 'ReadWrite')
    try { Test-Settings busy } finally { $lock.Dispose() }

    Test-Settings upgrade
    if (!$app.WaitForExit(30000) -or $app.ExitCode -ne 0) { throw 'Initial app did not hand off successfully.' }
    $null = Wait-Result 'NSIS version change' { (Get-InstalledVersion) -eq $target } 90
    $expected = (Get-Content -LiteralPath (Join-Path $feed 'expected.sha256') -Raw).Trim()
    if ((Get-FileHash -LiteralPath $exe).Hash -ne $expected -or $initialHash -eq $expected) {
        throw 'Installed executable does not match the signed target bundle.'
    }
    $relaunched = Wait-Result 'automatic relaunch of the installed executable' { Get-InstalledProcess } 45
    if ($relaunched.Id -eq $app.Id -or !$relaunched.WaitForInputIdle(20000) -or $relaunched.HasExited) {
        throw 'Automatic relaunch did not initialize.'
    }
    $restartElevated = [UpdateElevation]::Elevated($relaunched.Handle)
    Write-Host "PASS  Installed $target, matched package digest and relaunched. TokenElevation=$restartElevated"
    # NSIS RunAsUser may drop the diagnostic environment. If so, reopen the
    # already relaunched program explicitly with a fresh local WebView2 port.
    if (!(Test-Document)) {
        Stop-InstalledProcess
        $app = Start-Desktop (!$restartElevated -and $elevated)
        Write-Host 'Attached to a new launch after observing the NSIS restart'
    }
    Test-Settings reopened
    if ((Get-SyntheticRecord) -ne $identity) { throw 'Original assistant identity lost during upgrade.' }
    Write-Host 'PASS  Updated UI, retained preview channel, same SQLite assistant and current-version check'
} finally {
    Stop-InstalledProcess
    Invoke-Setup $uninstall
    $null = Wait-Result 'uninstall' {
        !(Test-Path -LiteralPath $registration) -and !(Test-Path -LiteralPath $exe) -and
            !(Test-Path -LiteralPath $uninstall)
    }
    Write-Host 'PASS  Uninstalled the test application'
}
