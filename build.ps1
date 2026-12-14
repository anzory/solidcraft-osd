param(
    [string]$WasmTools = "wasm-tools",
    [string]$Cli = "solidcraft-cli",
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath $PSScriptRoot
try {
    $cargoFlags = @('--locked')
    if ($Offline) { $cargoFlags += '--offline' }
    cargo test --workspace @cargoFlags
    if ($LASTEXITCODE) { throw 'Rust tests failed.' }
    # Rust panic messages can embed local paths even when debug info is stripped.
    $pathFlags = @(
        "--remap-path-prefix=$HOME=/home/build"
        "--remap-path-prefix=$PSScriptRoot=/src/solidcraft-osd"
    )
    $wasmConfig = 'target.wasm32-unknown-unknown.rustflags=' + (ConvertTo-Json -Compress -InputObject $pathFlags)
    cargo build --workspace --target wasm32-unknown-unknown --release --config $wasmConfig @cargoFlags
    if ($LASTEXITCODE) { throw 'Wasm build failed.' }
    foreach ($folder in 'package','importer/package') {
        $core = if ($folder -eq 'package') { 'solidcraft_osd' } else { 'solidcraft_osd_import' }
        $manifest = Get-Content -LiteralPath $folder/plugin.json -Raw -Encoding utf8 | ConvertFrom-Json
        $module = Join-Path $folder $manifest.runtime.module
        & $WasmTools component new "target/wasm32-unknown-unknown/release/$core.wasm" -o $module
        if ($LASTEXITCODE) { throw 'Component creation failed.' }
        New-Item -ItemType Directory -Force -Path dist | Out-Null
        $zip = "dist/$($manifest.id)-$($manifest.version).zip"
        Compress-Archive -LiteralPath @("$folder/plugin.json", $module, "$folder/tests", "$folder/batch.svg", "$folder/single.svg") -DestinationPath $zip -Force
        & $Cli plugin check $zip
        if ($LASTEXITCODE) { throw "SolidCraft rejected $zip." }
        & $Cli plugin test $zip --require-cases
        if ($LASTEXITCODE) { throw "SolidCraft tests failed for $zip." }
        Get-FileHash -LiteralPath $zip -Algorithm SHA256
    }
} finally {
    Pop-Location
}
