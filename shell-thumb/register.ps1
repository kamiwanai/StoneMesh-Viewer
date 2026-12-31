# Optional per-user registration for the StoneMesh GLB thumbnail provider.
# Writes ONLY HKCU\Software\Classes\CLSID\{our CLSID} and
# HKCU\Software\Classes\.glb\ShellEx\{e357fccd-a995-4576-b01f-234630154e96}.
# It refuses to shadow any existing thumbnail provider (HKLM/HKCR/HKCU,
# extension, SystemFileAssociations or ProgID chain) unless it already points
# to our exact CLSID. It never changes .glb associations/default values, never
# writes HKLM, never sets DisableProcessIsolation, and never restarts Explorer
# or clears the cache. NOT executed by the SM16 task. Review before running.
param(
    [Parameter(Mandatory = $true)][string]$DllPath,
    [switch]$ConfirmWrite
)
$ErrorActionPreference = 'Stop'
if (-not $ConfirmWrite) {
    throw 'Refusing to write HKCU without -ConfirmWrite. This script is for explicit opt-in testing only.'
}
$clsid = '{7C4F3A52-9D61-4E2B-A8F4-5B2E6D1C9A70}'
$handler = '{e357fccd-a995-4576-b01f-234630154e96}'
$providerName = 'StoneMesh GLB Thumbnail Provider'
$dllName = 'StoneMeshThumb.dll'
$resolved = (Resolve-Path -LiteralPath $DllPath).Path
if ([IO.Path]::GetFileName($resolved) -ine $dllName) {
    throw "Expected $dllName, got $([IO.Path]::GetFileName($resolved)). Refusing to register an unrelated DLL."
}
$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$hklm = [Microsoft.Win32.Registry]::LocalMachine
$hkcr = [Microsoft.Win32.Registry]::ClassesRoot
$base = 'Software\Classes'
$clsidPath = "$base\CLSID\$clsid"
$inprocPath = "$clsidPath\InprocServer32"
$extPath = "$base\.glb\ShellEx\$handler"

function Get-DefaultValue {
    param($Root, [string]$SubKey)
    $key = $null
    try {
        $key = $Root.OpenSubKey($SubKey, $false)
        if ($null -eq $key) { return $null }
        return [string]$key.GetValue('')
    } finally {
        if ($null -ne $key) { $key.Dispose() }
    }
}

# Collect ProgIDs from the existing association chain without modifying them.
$progIds = New-Object System.Collections.Generic.List[string]
foreach ($pair in @(
        @($hkcu, "$base\.glb"),
        @($hklm, "$base\.glb"),
        @($hkcr, '.glb'))) {
    $value = Get-DefaultValue $pair[0] $pair[1]
    if (-not [string]::IsNullOrWhiteSpace($value) -and -not $progIds.Contains($value.Trim())) {
        [void]$progIds.Add($value.Trim())
    }
}
# Windows UserChoice can override the default ProgID without changing .glb.
# Read only ProgId (never the hash), so an existing chosen app's provider is
# checked as well before installing our optional thumbnail association.
$userChoiceKey = $null
try {
    $userChoiceKey = $hkcu.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.glb\UserChoice', $false)
    if ($null -ne $userChoiceKey) {
        $chosenProgId = [string]$userChoiceKey.GetValue('ProgId')
        if (-not [string]::IsNullOrWhiteSpace($chosenProgId) -and -not $progIds.Contains($chosenProgId.Trim())) {
            [void]$progIds.Add($chosenProgId.Trim())
        }
    }
} finally {
    if ($null -ne $userChoiceKey) { $userChoiceKey.Dispose() }
}
$rels = New-Object System.Collections.Generic.List[string]
[void]$rels.Add(".glb\ShellEx\$handler")
[void]$rels.Add("SystemFileAssociations\.glb\ShellEx\$handler")
foreach ($progId in $progIds) {
    if ($progId -notmatch '[\\/]' -and $progId -notmatch ':') {
        [void]$rels.Add("$progId\ShellEx\$handler")
    }
}
# Refuse to shadow any existing provider unless it is already our exact CLSID.
foreach ($rel in $rels) {
    foreach ($check in @(
            @('HKCU', $hkcu, $base),
            @('HKLM', $hklm, $base),
            @('HKCR', $hkcr, ''))) {
        $label = $check[0]
        $root = $check[1]
        $prefix = $check[2]
        $path = if ($prefix) { "$prefix\$rel" } else { $rel }
        $existing = Get-DefaultValue $root $path
        if (-not [string]::IsNullOrWhiteSpace($existing) -and $existing.Trim() -ine $clsid) {
            throw "Existing $label thumbnail provider at $path points to '$($existing.Trim())'; refusing to shadow it."
        }
    }
}

# If our CLSID already exists in HKCU, only update a value that is clearly ours
# (or missing). Never take over a key that looks like unrelated data.
$existingDesc = Get-DefaultValue $hkcu $clsidPath
$existingInproc = Get-DefaultValue $hkcu $inprocPath
if (-not [string]::IsNullOrWhiteSpace($existingDesc) -and $existingDesc.Trim() -ne $providerName) {
    throw "HKCU\$clsidPath already exists with description '$existingDesc'; refusing to overwrite it."
}
if (-not [string]::IsNullOrWhiteSpace($existingInproc)) {
    $existingName = [IO.Path]::GetFileName($existingInproc.Trim().Trim('"'))
    if ($existingName -ine $dllName) {
        throw "HKCU\$inprocPath already points to '$existingInproc'; refusing to overwrite an unrelated DLL."
    }
}

$inproc = $null
$clsidKey = $null
$handlerKey = $null
try {
    $inproc = $hkcu.CreateSubKey($inprocPath)
    $inproc.SetValue('', $resolved, [Microsoft.Win32.RegistryValueKind]::String)
    $inproc.SetValue('ThreadingModel', 'Apartment', [Microsoft.Win32.RegistryValueKind]::String)
    $clsidKey = $hkcu.CreateSubKey($clsidPath)
    $clsidKey.SetValue('', $providerName, [Microsoft.Win32.RegistryValueKind]::String)
    # Default COM isolation is required; make sure no stale opt-out exists under our key.
    $clsidKey.DeleteValue('DisableProcessIsolation', $false)
    $handlerKey = $hkcu.CreateSubKey($extPath)
    $handlerKey.SetValue('', $clsid, [Microsoft.Win32.RegistryValueKind]::String)
} finally {
    if ($null -ne $handlerKey) { $handlerKey.Dispose() }
    if ($null -ne $clsidKey) { $clsidKey.Dispose() }
    if ($null -ne $inproc) { $inproc.Dispose() }
}
Write-Output "Registered per-user GLB thumbnail provider (HKCU only): $clsid -> $resolved"
Write-Output "Rollback: .\unregister.ps1 -DllPath `"$resolved`" -ConfirmWrite"
Write-Output 'Default COM isolation is kept (no DisableProcessIsolation). Restarting Explorer/signing out and cache refresh remain manual steps.'
