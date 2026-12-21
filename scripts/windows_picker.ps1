# Windows PowerShell supplies the .NET Framework UI Automation assemblies.
using namespace System.Windows.Automation
param([int]$AppId, [string]$Title, [string]$Folder)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    (Get-Process -Id $AppId).ProcessName -ne 'thousandponds' -or
    !(Test-Path -LiteralPath $Folder -PathType Container)) {
    throw 'Expected the disposable Windows picker test'
}

# The runner's parent pwsh module path can shadow Windows PowerShell's Get-Acl.
$acl = [IO.Directory]::GetAccessControl($Folder)
$inherited = $acl.GetAccessRules($false, $true, [Security.Principal.SecurityIdentifier])
if (!($inherited | Where-Object {
    $_.IdentityReference.Value -eq 'S-1-5-32-545' -and $_.AccessControlType -eq 'Allow' -and
    ($_.FileSystemRights -band [Security.AccessControl.FileSystemRights]::WriteData)
})) { throw 'Picker fixture lacks inherited Users write access' }

# The common dialog can expose its controls as ordinary child HWNDs even if
# the runner has no UI Automation tree. No global keys, focus or clipboard.
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class FolderDialog {
    delegate bool Visit(IntPtr hwnd, IntPtr data);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    public static extern IntPtr FindWindow(string className, string windowName);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr hwnd, Visit fn, IntPtr data);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr hwnd);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr hwnd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern int GetClassName(IntPtr hwnd, StringBuilder name, int count);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr w, string text);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);

    static string Class(IntPtr h) {
        var name = new StringBuilder(128);
        GetClassName(h, name, name.Capacity);
        return name.ToString();
    }
    static bool Owned(IntPtr h, int process) {
        uint pid;
        return GetWindowThreadProcessId(h, out pid) != 0 && pid == process;
    }

    public static string Controls;
    public static bool Choose(IntPtr dialog, int process, string folder) {
        if (!Owned(dialog, process)) throw new Exception("Unexpected picker owner");
        var fields = new List<IntPtr>();
        var details = new HashSet<string>();
        var ok = IntPtr.Zero;
        EnumChildWindows(dialog, (h, data) => {
            if (!Owned(h, process) || !IsWindowVisible(h)) return true;
            string cls = Class(h);
            int id = GetDlgCtrlID(h);
            if (details.Count < 40) details.Add(cls + ":" + id);
            if (!IsWindowEnabled(h)) return true;
            if (cls == "Button" && id == 1) ok = h;
            if (cls == "Edit" && (id == 1152 || Class(GetParent(h)).StartsWith("ComboBox")))
                fields.Add(h);
            return true;
        }, IntPtr.Zero);
        Controls = String.Join(" ", details);
        if (fields.Count != 1) return false;
        if (SendMessage(fields[0], 0x000C, IntPtr.Zero, folder) == IntPtr.Zero)
            throw new Exception("Picker rejected WM_SETTEXT");
        // BM_CLICK on the native Select Folder button, or the common dialog's IDOK.
        return ok != IntPtr.Zero ? PostMessage(ok, 0x00F5, IntPtr.Zero, IntPtr.Zero)
            : PostMessage(dialog, 0x0111, new IntPtr(1), IntPtr.Zero);
    }
}
'@

$watch = [Diagnostics.Stopwatch]::StartNew()
do {
    Start-Sleep -Milliseconds 250
    $handle = [FolderDialog]::FindWindow('#32770', $Title)
    if ($handle -eq [IntPtr]::Zero) { continue }
    if ([FolderDialog]::Choose($handle, $AppId, $Folder)) {
        Start-Sleep -Milliseconds 500
        if ([FolderDialog]::FindWindow('#32770', $Title) -ne $handle) { exit 0 }
        break
    }
} while ($watch.Elapsed.TotalSeconds -lt 8)
if ($handle -eq [IntPtr]::Zero) { throw 'Native project picker did not appear' }

# Some Shell versions render the edit or the button through DirectUI.
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$dialog = [AutomationElement]::FromHandle($handle)
if ($dialog.Current.ProcessId -ne $AppId) { throw 'Unexpected picker owner' }
$controls = $dialog.FindAll([TreeScope]::Descendants, [Condition]::TrueCondition)
$ok = $controls | Where-Object { $_.Current.AutomationId -eq '1' -and
    $_.Current.ControlType -eq [ControlType]::Button } | Select-Object -First 1
if ($ok) {
    foreach ($field in $controls) {
        if ($field.Current.AutomationId -notin 'FileNameControlHost','1148','1152','1001') { continue }
        $value = $null
        if (!$field.TryGetCurrentPattern([ValuePattern]::Pattern, [ref]$value)) { continue }
        $value.SetValue($Folder)
        $ok.GetCurrentPattern([InvokePattern]::Pattern).Invoke()
        exit 0
    }
}
$types = $controls | Select-Object -First 40 | ForEach-Object {
    $id = $_.Current.AutomationId
    if ($id -notmatch '^(?:[0-9]+|FileNameControlHost)$') { $id = '-' }
    $_.Current.ControlType.ProgrammaticName + ':' + $id
}
throw "Picker controls unavailable. Win32 $([FolderDialog]::Controls) UIA $types"
