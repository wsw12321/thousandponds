#requires -Version 7.2
# Run the same authorization entry as the native picker in a fresh user profile.
[CmdletBinding()]
param([switch] $ConfirmDisposable, [switch] $Child)

$ErrorActionPreference = 'Stop'
if (!$ConfirmDisposable -or !$IsWindows -or
    (!$Child -and ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted'))) {
    throw 'Only on a fresh, disposable GitHub-hosted Windows runner'
}
if ($Child) {
    $me = [Security.Principal.WindowsIdentity]::GetCurrent()
    if ($me.Name.Split('\')[-1] -ne (Split-Path $PSScriptRoot -Leaf) -or
        $PSScriptRoot -notmatch '^[A-Z]:\\Ponds[0-9a-f]{10}$' -or
        [Security.Principal.WindowsPrincipal]::new($me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Expected a standard user'
    }
    Write-Output 'PASS standard user, no Administrators membership'
    # Start-Process -Credential can inherit the runner's environment even
    # when Windows has loaded the new profile. Resolve the actual token's profile.
    $profiles = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList'
    $profileDir = Get-ItemPropertyValue "$profiles\$($me.User.Value)" ProfileImagePath
    if ((Split-Path $profileDir -Leaf) -ne (Split-Path $PSScriptRoot -Leaf)) { throw 'Unexpected user profile' }
    $env:USERPROFILE = $env:HOME = $profileDir
    $env:APPDATA = Join-Path $profileDir 'AppData\Roaming'
    $env:LOCALAPPDATA = Join-Path $profileDir 'AppData\Local'
    $env:TEMP = $env:TMP = [IO.Directory]::CreateDirectory((Join-Path $env:LOCALAPPDATA 'Temp')).FullName
    $docs = [IO.Directory]::CreateDirectory((Join-Path $profileDir 'Documents')).FullName
    $env:PONDS_TEST_PROFILE = Join-Path $env:LOCALAPPDATA 'com.water555.thousandponds/local-v1'
    $env:PONDS_TEST_PROJECTS = Join-Path $docs 'Picker projects'
    $env:PONDS_TEST_PARENT = Join-Path $PSScriptRoot 'limited'
    $env:PONDS_TEST_FOREIGN = Join-Path $PSScriptRoot 'foreign'
    if (Test-Path $env:PONDS_TEST_PROFILE) { throw 'Profile not empty' }
    $null = New-Item -Type Directory $env:PONDS_TEST_PROJECTS
    $shared = New-Item -Type Directory (Join-Path $env:PONDS_TEST_PROJECTS 'shared')
    icacls $shared.FullName /grant '*S-1-5-32-545:(OI)(CI)(M)' | Out-Null
    if ($LASTEXITCODE) { throw 'Failed to create shared fixture' }
    foreach ($base in $env:PONDS_TEST_PROJECTS, $env:PONDS_TEST_PARENT, $shared.FullName) {
        foreach ($name in 'plain','git-project') {
            $dir = New-Item -Type Directory (Join-Path $base $name)
            $acl = Get-Acl -LiteralPath $dir.FullName
            if (!$acl.GetOwner([Security.Principal.SecurityIdentifier]).Equals($me.User) -or
                !$acl.Access.Where({ $_.IsInherited })) { throw 'Expected owned directory with inherited permissions' }
        }
        git init --quiet $dir.FullName
        if ($LASTEXITCODE) { throw 'git init failed' }
        Write-Output 'PASS plain and git owned by standard user, inherited ACL'
    }
    $null = New-Item -Type Directory (Join-Path $shared.FullName 'plain\child')
    $outside = New-Item -Type Directory (Join-Path $shared.FullName 'plain-other')
    $null = New-Item -Type Junction (Join-Path $shared.FullName 'plain\escape') -Target $outside.FullName
    foreach ($name in 'plain','git-project','plain/child') {
        $acl = Get-Acl -LiteralPath (Join-Path $shared.FullName $name)
        $rules = $acl.GetAccessRules($false, $true, [Security.Principal.SecurityIdentifier])
        if (!($rules | Where-Object {
            $_.IdentityReference.Value -eq 'S-1-5-32-545' -and $_.AccessControlType -eq 'Allow' -and
            ($_.FileSystemRights -band [Security.AccessControl.FileSystemRights]::WriteData)
        })) { throw "Fixture lacks inherited Users write access: $name" }
        Write-Output "PASS inherited Users write access: $name"
    }
    & "$PSScriptRoot/test.exe" windows_picker_authorization --ignored --exact --nocapture
    exit $LASTEXITCODE
}

$tests = @(cargo test --locked -p thousandponds-runtime --test windows_projects --no-run --message-format=json |
    ConvertFrom-Json | Where-Object { $_.target.name -eq 'windows_projects' -and $_.executable })
if ($LASTEXITCODE) { throw 'Cannot build Windows selection test' }
if ($tests.Count -ne 1) { throw 'Expected exactly one test executable' }
$name = 'Ponds' + [guid]::NewGuid().ToString('N').Substring(0,10)
$work = New-Item -Type Directory (Join-Path "$env:SystemDrive\" $name)
icacls $work.FullName /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if ($LASTEXITCODE) { throw 'Failed to configure fixture root' }
Copy-Item $tests[0].executable "$work/test.exe"
Copy-Item $PSCommandPath "$work/run.ps1"
$null = New-Item -Type Directory "$work/foreign"
$null = New-Item -Type Directory "$work/limited"
$password = ConvertTo-SecureString ("a9!" + [guid]::NewGuid().ToString('N').ToUpperInvariant()) -AsPlainText -Force
$user = New-LocalUser -Name $name -Password $password
try {
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
    # The parent allows directory creation and attribute reads, but not reading
    # its security descriptor. Children inherit full access for the test user.
    icacls "$work/limited" /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' "*$($user.SID):(RD,AD,REA,X,RA,S)" | Out-Null
    if ($LASTEXITCODE) { throw 'Failed to configure parent' }
    icacls "$work/limited" /grant "*$($user.SID):(OI)(CI)(IO)F" | Out-Null
    if ($LASTEXITCODE) { throw 'Failed to configure inheritance' }
    $cred = [PSCredential]::new(".\$name", $password)
    $p = Start-Process "$PSHOME/pwsh.exe" -Credential $cred -LoadUserProfile -Wait -PassThru -WorkingDirectory $work -ArgumentList '-NoProfile','-File',"$work/run.ps1",'-Child','-ConfirmDisposable' -RedirectStandardOutput "$work/out" -RedirectStandardError "$work/err"
    Get-Content "$work/out", "$work/err"
    if ($p.ExitCode) { throw 'Standard user project selection failed' }
} finally {
    Remove-LocalUser -SID $user.SID
}
