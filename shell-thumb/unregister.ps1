# Optional per-user removal of the StoneMesh GLB thumbnail provider.
# Verifies first that the HKCU .glb shell handler points to our exact CLSID
# and that our CLSID key description + InprocServer32 path match the supplied
# DLL path before removing anything. Leaves .glb, ShellEx and all unrelated
# provider data untouched. Never touches HKLM or associations.
# NOT executed by the SM16 task.
param(
    [Parameter(Mandatory = $true)][string]$DllPath,
    [switch]$ConfirmWrite
)
$ErrorActionPreference = 'Stop'
if (-not $ConfirmWrite) {
    throw 'Refusing to write HKCU without -ConfirmWrite.'
}
$clsid = '{7C4F3A52-9D61-4E2B-A8F4-5B2E6D1C9A70}'
$handler = '{e357fccd-a995-4576-b01f-234630154e96}'
$providerName = 'StoneMesh GLB Thumbnail Provider'
$dllName = 'StoneMeshThumb.dll'
$expected = [IO.Path]::GetFullPath($DllPath).TrimEnd('\')
if ([IO.Path]::GetFileName($expected) -ine $dllName) {
    throw "Expected $dllName, got $([IO.Path]::GetFileName($expected)). Refusing to unregister an unrelated DLL."
}
$hkcu = [Microsoft.Win32.Registry]::CurrentUser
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

function Test-SubKey {
    param($Root, [string]$SubKey)
    $key = $null
    try {
        $key = $Root.OpenSubKey($SubKey, $false)
        return ($null -ne $key)
    } finally {
        if ($null -ne $key) { $key.Dispose() }
    }
}

# Phase 1: verify ownership without writing.
$handlerValue = Get-DefaultValue $hkcu $extPath
$handlerIsOurs = (-not [string]::IsNullOrWhiteSpace($handlerValue)) -and ($handlerValue.Trim() -ieq $clsid)

$clsidExists = Test-SubKey $hkcu $clsidPath
$clsidOwned = $false
if ($clsidExists) {
    $desc = Get-DefaultValue $hkcu $clsidPath
    $inproc = Get-DefaultValue $hkcu $inprocPath
    $recorded = ([string]$inproc).Trim().Trim('"')
    $recordedFull = ''
    if ($recorded) {
        try { $recordedFull = [IO.Path]::GetFullPath($recorded).TrimEnd('\') } catch { $recordedFull = '' }
    }
    $clsidOwned = ($desc.Trim() -eq $providerName) -and
        (-not [string]::IsNullOrWhiteSpace($recorded)) -and
        ([IO.Path]::GetFileName($recordedFull) -ieq $dllName) -and
        ($recordedFull -ieq $expected)
    if (-not $clsidOwned) {
        throw "Refusing to remove HKCU\${clsidPath}: it is not our exact installation (description '$desc', InprocServer32 '$inproc', expected '$expected')."
    }
}
if (-not $handlerIsOurs -and -not $clsidOwned) {
    if ($handlerValue) {
        Write-Output "Kept HKCU\$extPath because it points to '$handlerValue', not $clsid"
    } else {
        Write-Output "No per-user StoneMesh GLB thumbnail registration found under HKCU."
    }
    if ($clsidExists) { Write-Output "HKCU\$clsidPath exists but is not owned by this DLL path; left untouched." }
    return
}

# Phase 2: remove only verified-owned data.
$removedHandlerValue = $false
$handlerSubKeyEmpty = $false
$handlerKey = $null
try {
    $handlerKey = $hkcu.OpenSubKey($extPath, $true)
    if ($null -ne $handlerKey) {
        $current = [string]$handlerKey.GetValue('')
        if ($current.Trim() -ieq $clsid) {
            $handlerKey.DeleteValue('', $false)
            $removedHandlerValue = $true
            Write-Output "Removed our per-user .glb thumbnail handler value at HKCU\$extPath"
        }
        $handlerSubKeyEmpty = $removedHandlerValue -and $handlerKey.SubKeyCount -eq 0 -and $handlerKey.ValueCount -eq 0
    }
} finally {
    if ($null -ne $handlerKey) { $handlerKey.Dispose() }
}
if ($handlerSubKeyEmpty) {
    # The handler subkey is now empty after removing only our value; remove just
    # this leaf. Ancestor .glb and ShellEx keys are intentionally kept.
    $parent = $null
    try {
        $parent = $hkcu.OpenSubKey("$base\.glb\ShellEx", $true)
        if ($null -ne $parent) { $parent.DeleteSubKey($handler, $false) }
    } finally {
        if ($null -ne $parent) { $parent.Dispose() }
    }
}

if ($clsidOwned) {
    $hkcu.DeleteSubKeyTree($clsidPath, $false)
    Write-Output "Removed verified per-user CLSID key HKCU\$clsidPath"
}
Write-Output 'Unregistered. Existing thumbcache entries may persist until Windows refreshes its cache; restart Explorer/sign out manually if needed.'
