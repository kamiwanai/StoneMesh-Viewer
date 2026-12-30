param([ValidateSet("Install","Remove","Check")] [string]$Action="Check")
$ErrorActionPreference = 'Stop'
$root = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Classes',$Action -ne 'Check')
$exe = Join-Path $PSScriptRoot 'dist\StoneMeshViewer.exe'
$app = 'Applications\StoneMeshViewer.exe'
$verb = 'StoneMeshViewer'
$labels = @('Open in StoneMesh Viewer','Открыть в StoneMesh Viewer')
$label = if ([System.Globalization.CultureInfo]::CurrentUICulture.TwoLetterISOLanguageName -eq 'ru') {$labels[1]} else {$labels[0]}
$cmd = '"' + $exe + '" "%1"'
$icon = '"' + $exe + '",0'
$extensions = '.fbx','.obj','.glb','.gltf'
if (-not ('StoneMeshViewerRegistration' -as [type])) {Add-Type -Path "$PSScriptRoot\tools\ShellCheck.cs"}
function Get-SMValue($path,$name=''){
    $k=$root.OpenSubKey($path)
    if($k){try{return $k.GetValue($name)}finally{$k.Dispose()}}
}
function Set-SMValue($path,$name,$value){
    $k=$root.CreateSubKey($path)
    try{$k.SetValue($name,$value,[Microsoft.Win32.RegistryValueKind]::String)}finally{$k.Dispose()}
}
function Remove-SMValue($path,$name,$expected){
    $k=$root.OpenSubKey($path,$true)
    if(!$k){return}
    try{if($k.GetValue($name) -ceq $expected){$k.DeleteValue($name,$false)}}finally{$k.Dispose()}
}
function Remove-SMEmpty($path){
    $k=$root.OpenSubKey($path)
    if(!$k){return}
    $empty=($k.ValueCount -eq 0 -and $k.SubKeyCount -eq 0)
    $k.Dispose()
    if($empty){$root.DeleteSubKey($path,$false)}
}
function VerbPath($ext){"SystemFileAssociations\$ext\shell\$verb"}
if($Action -eq 'Install'){
    if(!(Test-Path -LiteralPath $exe -PathType Leaf)){throw "Missing $exe"}
    if($root.OpenSubKey($app) -and (Get-SMValue $app 'StoneMeshViewerOwner') -ne $exe){throw "Existing registration $app"}
    Set-SMValue $app 'StoneMeshViewerOwner' $exe
    Set-SMValue "$app\shell\open\command" '' $cmd
    Set-SMValue $app 'FriendlyAppName' 'StoneMesh Viewer'
    foreach($ext in $extensions){
        Set-SMValue "$app\SupportedTypes" $ext ''
        $vp = VerbPath $ext
        if($root.OpenSubKey($vp) -and (Get-SMValue $vp 'StoneMeshViewerOwner') -ne $exe){throw "Existing registration $vp"}
        Set-SMValue $vp 'StoneMeshViewerOwner' $exe
        Set-SMValue $vp '' $label
        Set-SMValue $vp 'Icon' $icon
        Set-SMValue "$vp\command" '' $cmd
    }
}
if($Action -eq 'Remove'){
    if((Get-SMValue $app 'StoneMeshViewerOwner') -eq $exe){
        foreach($ext in $extensions){Remove-SMValue "$app\SupportedTypes" $ext ''}
        Remove-SMEmpty "$app\SupportedTypes"
        Remove-SMValue $app 'FriendlyAppName' 'StoneMesh Viewer'
        Remove-SMValue "$app\shell\open\command" '' $cmd
        Remove-SMValue $app 'StoneMeshViewerOwner' $exe
        foreach($key in "$app\shell\open\command","$app\shell\open","$app\shell",$app){Remove-SMEmpty $key}
    }
    foreach($ext in $extensions){
        $vp = VerbPath $ext
        if((Get-SMValue $vp 'StoneMeshViewerOwner') -eq $exe){
            foreach($knownLabel in $labels){Remove-SMValue $vp '' $knownLabel}
            Remove-SMValue $vp 'Icon' $icon
            Remove-SMValue $vp 'StoneMeshViewerOwner' $exe
            Remove-SMValue "$vp\command" '' $cmd
            foreach($key in "$vp\command",$vp,"SystemFileAssociations\$ext\shell","SystemFileAssociations\$ext"){Remove-SMEmpty $key}
        }
    }
}
if($Action -ne 'Check'){[StoneMeshViewerRegistration]::SHChangeNotify(0x08000000,0,[IntPtr]::Zero,[IntPtr]::Zero)}
foreach($ext in $extensions){
    $handlers=[StoneMeshViewerRegistration]::Handlers($ext)
    $vp = VerbPath $ext
    [pscustomobject]@{
        Ext=$ext
        Default=[StoneMeshViewerRegistration]::Default($ext)
        UserChoice=[Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\$ext\UserChoice","ProgId",$null)
        StoneMeshViewer=($handlers -contains $exe)
        Direct=(($labels -contains (Get-SMValue $vp '')) -and (Get-SMValue "$vp\command" '') -eq $cmd)
        Blender=(($handlers -match 'blender') -join ';')
    }
}
$root.Dispose()
