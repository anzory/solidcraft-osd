# Run each version in a separate PowerShell 7 process. Only the installed OSD reader is used.
param([ValidateSet(19,20)][int]$Version = 19, [string]$Folder)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$dll = Join-Path $env:ProgramData "Sprut Technology\SprutCAM\Version $Version\MachineMaker\MachineMaker_Data\Managed\MachineCore.dll"
$assembly = [Reflection.Assembly]::LoadFrom($dll)
if ($assembly.Location -ne $dll) { throw 'Use a fresh pwsh process for each MachineMaker version.' }
$osdReader = $assembly.GetType('Assets.Scripts.Model.OSD.OSDReader', $true)
$examples = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\examples')).Path
function Test-OsdFile([string]$Path, [int]$Triangles, [int]$Edges, [double[]]$Bounds) {
    $mesh = $osdReader::Read($Path, [Threading.CancellationToken]::None).GetAwaiter().GetResult()
    if ($mesh.OGLVersion -ne 2 -or $mesh.Vertices.Count -ne 3*$Triangles -or
        $mesh.Normals.Count -ne $mesh.Vertices.Count -or $mesh.Lines.Count -ne $Edges) {
        throw "Unexpected geometry in $Path"
    }
    $actual = foreach ($coord in 'x','y','z') {
        $range = $mesh.Vertices | Measure-Object -Minimum -Maximum -Property $coord
        $range.Minimum
        $range.Maximum
    }
    # MM 19 maps (X,Y,Z) to (-Z,X,Y) while reading. MM 20 keeps the original XYZ.
    if ($Version -eq 19) {
        $actual = @($actual[2],$actual[3],$actual[4],$actual[5],(-$actual[1]),(-$actual[0]))
    }
    foreach ($i in 0..5) {
        if ([Math]::Abs($actual[$i] - $Bounds[$i]) -gt 1e-4) { throw "Bad extents for $Path" }
    }
    "PASS | MM $Version | $(Split-Path -Leaf $Path) | $Triangles triangles | $Edges lines"
}
foreach ($name in 'Bracket.osd','Bracket-TheCAM.osd') {
    Test-OsdFile (Join-Path $examples $name) 382 82 @(-12,38,7,37,3,15)
}
Test-OsdFile (Join-Path $examples 'Reimport\Table-edited.osd') 230 124 @(-75,75,-31,31,-48,-40)
if (-not $Folder) { $Folder = Join-Path $examples 'MachineMaker\MiniMill-Spindle\Images' }
if (@(Get-ChildItem -LiteralPath $Folder -File).Count -ne 4) { throw 'Expected the four OSD set members.' }
Test-OsdFile (Join-Path $Folder '0001_Frame.osd') 1162 328 @(-90,90,-68,88,-86,85)
Test-OsdFile (Join-Path $Folder '0002_Saddle.osd') 36 36 @(-50,50,-36,36,-62,-48)
Test-OsdFile (Join-Path $Folder '0003_Table.osd') 76 60 @(-75,75,-31,31,-48,-40)
Test-OsdFile (Join-Path $Folder '0004_Head.osd') 2682 568 @(-26,26,-19,50,-0,83)
