param([ValidateSet("Install","Remove","Check")] [string]$Action="Check")
$ErrorActionPreference = 'Stop'
$root = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Classes',$Action -ne 'Check')
$exe = Join-Path $PSScriptRoot 'dist\QuickMesh.exe'
$app = 'Applications\QuickMesh.exe'
$cmd = '"' + $exe + '" "%1"'
$extensions = '.fbx','.obj','.glb','.gltf'
if (-not ('QuickMeshRegistration' -as [type])) {Add-Type -Path "$PSScriptRoot\tools\ShellCheck.cs"}
function Get-QMValue($path,$name=''){
    $k=$root.OpenSubKey($path)
    if($k){try{return $k.GetValue($name)}finally{$k.Dispose()}}
}
function Set-QMValue($path,$name,$value){
    $k=$root.CreateSubKey($path)
    try{$k.SetValue($name,$value,[Microsoft.Win32.RegistryValueKind]::String)}finally{$k.Dispose()}
}
function Remove-QMValue($path,$name,$expected){
    $k=$root.OpenSubKey($path,$true)
    if(!$k){return}
    try{if($k.GetValue($name) -ceq $expected){$k.DeleteValue($name,$false)}}finally{$k.Dispose()}
}
function Remove-QMEmpty($path){
    $k=$root.OpenSubKey($path)
    if(!$k){return}
    $empty=($k.ValueCount -eq 0 -and $k.SubKeyCount -eq 0)
    $k.Dispose()
    if($empty){$root.DeleteSubKey($path,$false)}
}
if($Action -eq 'Install'){
    if(!(Test-Path -LiteralPath $exe -PathType Leaf)){throw "Missing $exe"}
    if($root.OpenSubKey($app) -and (Get-QMValue $app 'QuickMeshOwner') -ne $exe){throw "Existing registration $app"}
    Set-QMValue $app 'QuickMeshOwner' $exe
    Set-QMValue "$app\shell\open\command" '' $cmd
    Set-QMValue $app 'FriendlyAppName' 'QuickMesh'
    foreach($ext in $extensions){Set-QMValue "$app\SupportedTypes" $ext ''}
}
if($Action -eq 'Remove' -and (Get-QMValue $app 'QuickMeshOwner') -eq $exe){
    foreach($ext in $extensions){Remove-QMValue "$app\SupportedTypes" $ext ''}
    Remove-QMEmpty "$app\SupportedTypes"
    Remove-QMValue $app 'FriendlyAppName' 'QuickMesh'
    Remove-QMValue "$app\shell\open\command" '' $cmd
    Remove-QMValue $app 'QuickMeshOwner' $exe
    foreach($key in "$app\shell\open\command","$app\shell\open","$app\shell",$app){Remove-QMEmpty $key}
}
if($Action -ne 'Check'){[QuickMeshRegistration]::SHChangeNotify(0x08000000,0,[IntPtr]::Zero,[IntPtr]::Zero)}
foreach($ext in $extensions){
    $handlers=[QuickMeshRegistration]::Handlers($ext)
    [pscustomobject]@{
        Ext=$ext
        Default=[QuickMeshRegistration]::Default($ext)
        UserChoice=[Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\$ext\UserChoice","ProgId",$null)
        QuickMesh=($handlers -contains $exe)
        Blender=(($handlers -match 'blender') -join ';')
    }
}
$root.Dispose()
