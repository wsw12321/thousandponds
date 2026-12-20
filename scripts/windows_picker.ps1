# Windows PowerShell supplies the .NET Framework UI Automation assemblies.
using namespace System.Windows.Automation
param([int]$AppId, [string]$Title, [string]$Folder)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Process -Id $AppId).ProcessName -ne 'thousandponds' -or
    !(Test-Path -LiteralPath $Folder -PathType Container)) {
    throw 'Expected the disposable Windows picker test'
}
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class FolderDialog {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    public static extern IntPtr FindWindow(string className, string windowName);
}
'@

function Find-Control($Window, $Id) {
    $condition = [PropertyCondition]::new([AutomationElement]::AutomationIdProperty, $Id)
    $Window.FindFirst([TreeScope]::Descendants, $condition)
}

# Scope every action to this process's native common dialog. No global keys or clipboard.
$watch = [Diagnostics.Stopwatch]::StartNew()
do {
    Start-Sleep -Milliseconds 200
    $handle = [FolderDialog]::FindWindow('#32770', $Title)
    if ($handle -eq [IntPtr]::Zero) { continue }
    $dialog = [AutomationElement]::FromHandle($handle)
    if ($dialog.Current.ProcessId -ne $AppId) { throw 'Unexpected picker owner' }
    $field = Find-Control $dialog 'FileNameControlHost'
    if (!$field) { $field = Find-Control $dialog '1148' }
    $ok = Find-Control $dialog '1'
    if (!$field -or !$ok) { continue }
    $inputPattern = $null
    if (!$field.TryGetCurrentPattern([ValuePattern]::Pattern, [ref]$inputPattern)) {
        $edit = [PropertyCondition]::new([AutomationElement]::ControlTypeProperty, [ControlType]::Edit)
        $field = $field.FindFirst([TreeScope]::Descendants, $edit)
        if (!$field) { continue }
        $inputPattern = $field.GetCurrentPattern([ValuePattern]::Pattern)
    }
    if ($field.Current.IsKeyboardFocusable) { $field.SetFocus() }
    $inputPattern.SetValue($Folder)
    $ok.GetCurrentPattern([InvokePattern]::Pattern).Invoke()
    exit 0
} while ($watch.Elapsed.TotalSeconds -lt 15)
if ($handle -eq [IntPtr]::Zero) { throw 'Native project picker did not appear' }
throw 'Native project picker controls did not appear'
