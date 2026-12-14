# Run each version in a separate PowerShell 7 process. Only the installed OSD reader is used.
param([ValidateSet(19,20)][int]$Version = 19, [string]$Folder)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$dll = Join-Path $env:ProgramData "Sprut Technology\SprutCAM\Version $Version\MachineMaker\MachineMaker_Data\Managed\MachineCore.dll"
$assembly = [Reflection.Assembly]::LoadFrom($dll)
if ($assembly.Location -ne $dll) { throw 'Use a fresh pwsh process for each MachineMaker version.' }
$osdReader = $assembly.GetType('Assets.Scripts.Model.OSD.OSDReader', $true)
$examples = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\examples')).Path
function Test-MachineSnaps([string]$Name, [int]$Points, [int]$Lines, [int]$Arcs, [double]$Radius, [bool]$Closed) {
    $path = Join-Path $examples "Snaps\$Name-snaps.osd"
    $mesh = $osdReader::Read($path, [Threading.CancellationToken]::None).GetAwaiter().GetResult()
    $counts = @{ SnapPoint = 0; SnapLine = 0; SnapArc = 0 }
    foreach ($snap in $mesh.SnapObjects) {
        $type = $snap.GetType().Name
        if (-not $counts.ContainsKey($type)) { throw "Unexpected snap type $type" }
        $counts[$type]++
        $n = $snap.Normal
        $squared = $n.x*$n.x + $n.y*$n.y + $n.z*$n.z
        if (-not ([Math]::Abs($squared-1) -lt 1e-5)) { throw "Bad normal in $Name" }
        if ($type -eq 'SnapArc') {
            $p = $snap.Center
            $x, $y, $z = if ($Version -eq 19) { $p.y; $p.z; -$p.x } else { $p.x; $p.y; $p.z }
            $cx, $cy, $bottom, $top = if ($Closed) { -2; 16; 3; 15 } else { 0; 0; 0; 8 }
            if ([Math]::Abs($snap.Radius-$Radius) -gt 1e-5 -or
                [Math]::Abs($x-$cx) -gt 1e-5 -or [Math]::Abs($y-$cy) -gt 1e-5 -or
                [Math]::Min([Math]::Abs($z-$bottom),[Math]::Abs($z-$top)) -gt 1e-5) {
                throw "Bad arc geometry in $Name"
            }
            $a, $b = $snap.Start, $snap.End
            $gap = [Math]::Abs($a.x-$b.x) + [Math]::Abs($a.y-$b.y) + [Math]::Abs($a.z-$b.z)
            if (($gap -lt 1e-5) -ne $Closed) { throw "Bad arc endpoints in $Name" }
        }
    }
    if ($counts.SnapPoint -ne $Points -or $counts.SnapLine -ne $Lines -or $counts.SnapArc -ne $Arcs) {
        throw "Unexpected snaps in $Name $(ConvertTo-Json -Compress $counts)"
    }
    "PASS | MM $Version | $Name | $Points points, $Lines directed lines, $Arcs arcs"
}
Test-MachineSnaps 'Cube' 6 24 0 0 $false
Test-MachineSnaps 'Bracket' 8 36 2 4 $true
Test-MachineSnaps 'HalfCylinder' 3 6 4 10 $false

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
