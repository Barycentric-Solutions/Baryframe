# In front of each command that runs on this computer.
$ProgressPreference='SilentlyContinue'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);$OutputEncoding=[Console]::OutputEncoding
# npm and its like come as .ps1 and .cmd. PowerShell takes the .ps1, which many computers refuse to run. The .cmd does the same.
foreach($BfD in "$env:PATH".Split(';')){if($BfD -and !$BfD.StartsWith($env:SystemRoot,'OrdinalIgnoreCase') -and [IO.Directory]::Exists($BfD)){try{foreach($BfF in [IO.Directory]::GetFiles($BfD,'*.ps1')){
 $BfC=[IO.Path]::ChangeExtension($BfF,'cmd');$BfN='alias:'+[IO.Path]::GetFileNameWithoutExtension($BfF);$BfI=$ExecutionContext.SessionState.InvokeProvider.Item
 if([IO.File]::Exists($BfC) -and !$BfI.Exists($BfN)){$null=$BfI.Set($BfN,$BfC)}}}catch{}}}
if($env:BF_STRICT){$ErrorActionPreference='Stop'}
# ---- only in confinement
# The folders above the project are closed to a command, and some cmdlets look at each of them on the way to a path. The ones here do
# the same work without that.
$global:BfHere=[Management.Automation.SessionState].GetProperty('Internal',[Reflection.BindingFlags]'Instance,NonPublic').GetValue($ExecutionContext.SessionState,$null)
$global:BfStacks=@{}
function global:BfGo([string]$f){
 $b=[Reflection.BindingFlags]'Instance,NonPublic,Public';$i=$global:BfHere;$n=$f.Substring(0,1)
 $d=Get-PSDrive -Name $n -PSProvider FileSystem -ErrorAction SilentlyContinue
 if(!$d){$d=[Management.Automation.PSDriveInfo]::new($n,(Get-PSProvider FileSystem),"${n}:\",'',$null);$g=$i.GetType().GetProperty('GlobalScope',$b).GetValue($i,$null);$null=$g.GetType().GetMethod('NewDrive',$b).Invoke($g,@($d))}
 $i.GetType().GetProperty('CurrentDrive',$b).SetValue($i,$d,$null)
 $i.GetType().GetProperty('ProvidersCurrentWorkingDrive',$b).GetValue($i,$null)[$d.Provider]=$d
 $d.CurrentLocation=$f.Substring(3).TrimEnd('\')
 $global:PWD=$i.GetType().GetProperty('CurrentLocation',$b).GetValue($i,$null)
}
# A path as the file system has it, or nothing for the registry and the like.
function global:BfFile([string]$t){
 $p=$null;$d=$null
 try{$f=$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($t,[ref]$p,[ref]$d);if($p.Name -eq 'FileSystem'){$f}}catch{}
}
function global:BfFull($v){foreach($t in $v){$f=BfFile $t;if($f){"Microsoft.PowerShell.Core\FileSystem::$f"}else{"$t"}}}
function global:BfRun($c,$b,$to){
 $a=@{}+$b;foreach($n in 'Path','LiteralPath'){if($a[$n]){$a[$n]=BfFull $a[$n]}}
 foreach($n in 'OutVariable','PipelineVariable','OutBuffer'){$a.Remove($n)}
 $a['ErrorAction']='SilentlyContinue';$a['ErrorVariable']='bfErrors';$bfErrors=@()
 try{&$c @a}catch{$to.ThrowTerminatingError($_)}
 # -Force first takes marks such as "read only" off a file. One that other folders share refuses that, and can be removed all the same.
 if($bfErrors -and $a['Force'] -and $c -like '*\Remove-Item'){
  $n=if($a['LiteralPath']){'LiteralPath'}else{'Path'};$l=@($a[$n]|Where-Object{$q=@{$n=$_};Test-Path @q -ErrorAction SilentlyContinue})
  if($l){$a[$n]=$l;$a.Remove('Force');$bfErrors=@();try{&$c @a}catch{$to.ThrowTerminatingError($_)}}
 }
 foreach($e in $bfErrors){if($e -is [Management.Automation.ErrorRecord]){$to.WriteError($e)}}
}
function global:Remove-Item{[CmdletBinding(DefaultParameterSetName='Path',SupportsShouldProcess=$true)]param(
 [Parameter(ParameterSetName='Path',Mandatory=$true,Position=0,ValueFromPipeline=$true,ValueFromPipelineByPropertyName=$true)][string[]]$Path,
 [Parameter(ParameterSetName='LiteralPath',Mandatory=$true,ValueFromPipelineByPropertyName=$true)][Alias('PSPath')][string[]]$LiteralPath,
 [string]$Filter,[string[]]$Include,[string[]]$Exclude,[switch]$Recurse,[switch]$Force,[string[]]$Stream)
 process{BfRun 'Microsoft.PowerShell.Management\Remove-Item' $PSBoundParameters $PSCmdlet}}
function global:Move-Item{[CmdletBinding(DefaultParameterSetName='Path',SupportsShouldProcess=$true)]param(
 [Parameter(ParameterSetName='Path',Mandatory=$true,Position=0,ValueFromPipeline=$true,ValueFromPipelineByPropertyName=$true)][string[]]$Path,
 [Parameter(ParameterSetName='LiteralPath',Mandatory=$true,ValueFromPipelineByPropertyName=$true)][Alias('PSPath')][string[]]$LiteralPath,
 [Parameter(Position=1,ValueFromPipelineByPropertyName=$true)][string]$Destination,[switch]$Force,[string]$Filter,[string[]]$Include,[string[]]$Exclude,[switch]$PassThru)
 process{BfRun 'Microsoft.PowerShell.Management\Move-Item' $PSBoundParameters $PSCmdlet}}
function global:Rename-Item{[CmdletBinding(DefaultParameterSetName='Path',SupportsShouldProcess=$true)]param(
 [Parameter(ParameterSetName='Path',Mandatory=$true,Position=0,ValueFromPipeline=$true,ValueFromPipelineByPropertyName=$true)][string]$Path,
 [Parameter(ParameterSetName='LiteralPath',Mandatory=$true,ValueFromPipelineByPropertyName=$true)][Alias('PSPath')][string]$LiteralPath,
 [Parameter(Mandatory=$true,Position=1,ValueFromPipelineByPropertyName=$true)][string]$NewName,[switch]$Force,[switch]$PassThru)
 process{BfRun 'Microsoft.PowerShell.Management\Rename-Item' $PSBoundParameters $PSCmdlet}}
function global:BfTo($b,$to){
 $l=$b['LiteralPath'];$w=if($l){$l}else{$b['Path']}
 if(!$w){return $true}
 $f=BfFile $w
 if(!$f -or $f -notmatch '^[A-Za-z]:\\'){try{Microsoft.PowerShell.Management\Set-Location -LiteralPath $w -ErrorAction Stop;return $true}catch{$to.WriteError($_);return $false}}
 if(!$l -and [Management.Automation.WildcardPattern]::ContainsWildcardCharacters($w)){$m=@(Resolve-Path -Path $w -ErrorAction SilentlyContinue);if($m.Count -eq 1){$f=$m[0].ProviderPath}}
 $e=$null
 try{if([IO.File]::GetAttributes($f) -band 16){BfGo ([IO.Path]::GetFullPath($f));return $true}else{$e="Cannot find path '$f' because it is not a folder."}}
 catch [UnauthorizedAccessException]{$e="Access to '$f' is denied."}catch{$e="Cannot find path '$f' because it does not exist."}
 $to.WriteError([Management.Automation.ErrorRecord]::new([Management.Automation.ItemNotFoundException]::new($e),'PathNotFound','ObjectNotFound',$w));$false
}
function global:Set-Location{[CmdletBinding(DefaultParameterSetName='Path')]param(
 [Parameter(ParameterSetName='Path',Position=0,ValueFromPipeline=$true,ValueFromPipelineByPropertyName=$true)][string]$Path,
 [Parameter(ParameterSetName='LiteralPath',Mandatory=$true,ValueFromPipelineByPropertyName=$true)][Alias('PSPath')][string]$LiteralPath,[switch]$PassThru)
 process{if((BfTo $PSBoundParameters $PSCmdlet) -and $PassThru){$PWD}}}
function global:Push-Location{[CmdletBinding(DefaultParameterSetName='Path')]param(
 [Parameter(ParameterSetName='Path',Position=0,ValueFromPipeline=$true,ValueFromPipelineByPropertyName=$true)][string]$Path,
 [Parameter(ParameterSetName='LiteralPath',ValueFromPipelineByPropertyName=$true)][Alias('PSPath')][string]$LiteralPath,[switch]$PassThru,[string]$StackName='')
 process{$was=$PWD.ProviderPath;if(BfTo $PSBoundParameters $PSCmdlet){if(!$BfStacks[$StackName]){$BfStacks[$StackName]=[Collections.Stack]::new()};$BfStacks[$StackName].Push($was);if($PassThru){$PWD}}}}
function global:Pop-Location{[CmdletBinding()]param([switch]$PassThru,[string]$StackName='')
 $s=$BfStacks[$StackName];if($s -and $s.Count){if((BfTo @{LiteralPath=$s.Pop()} $PSCmdlet) -and $PassThru){$PWD}}}
BfGo $env:BF_REPO
