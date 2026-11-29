param(
    [ValidateSet('bundle', 'single')]
    [string]$Mode = 'bundle'
)

# Keep this file ASCII-only: Windows PowerShell 5.1 reads BOM-less files as ANSI
# and mangles non-ASCII text, which breaks string literals.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Mode -eq 'single') {
        pnpm exec tauri build --no-bundle --features embed-models
    }
    else {
        pnpm exec tauri build --no-bundle
    }
    if ($LASTEXITCODE -ne 0) { throw "build failed (exit $LASTEXITCODE)" }

    # Resolve the real target dir via cargo metadata so CARGO_TARGET_DIR
    # or .cargo/config.toml target-dir overrides are respected.
    # cargo emits UTF-8 JSON. Windows PowerShell 5.1 decodes native output with
    # the console codepage (e.g. GBK), which mangles non-ASCII manifest text and
    # can swallow following quote characters, so ConvertFrom-Json fails.
    $manifest = Join-Path $root 'src-tauri\Cargo.toml'
    $prevEncoding = [Console]::OutputEncoding
    [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
    try {
        $metadata = cargo metadata --no-deps --format-version 1 --manifest-path $manifest 2>$null | Out-String
    }
    finally {
        [Console]::OutputEncoding = $prevEncoding
    }
    if (-not $metadata) { throw 'cargo metadata returned nothing' }
    $targetDir = ($metadata | ConvertFrom-Json).target_directory
    if (-not $targetDir) { throw 'could not resolve cargo target_directory' }

    $buildDir = Join-Path $targetDir 'release'
    $exe = Join-Path $buildDir 'de-noise.exe'
    if (-not (Test-Path $exe)) { throw "exe not found: $exe" }

    # Version comes from tauri.conf.json, same source the bundler uses.
    $version = (Get-Content (Join-Path $root 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version
    if (-not $version) { throw 'version missing in tauri.conf.json' }

    # Packaging output stays inside the project (<root>\release\portable) so it
    # is easy to find; only the cargo build cache lives in the shared target dir.
    $portable = Join-Path $root 'release\portable'

    if ($Mode -eq 'single') {
        $dst = Join-Path $portable 'single'
        Remove-Item $dst -Recurse -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory -Force $dst | Out-Null
        $name = "de-noise_$version.exe"
        Copy-Item $exe (Join-Path $dst $name)
        Write-Host "single exe: $(Join-Path $dst $name)"
    }
    else {
        $bundleDir = Join-Path $portable 'bundle'
        Remove-Item $bundleDir -Recurse -Force -ErrorAction SilentlyContinue
        $dst = Join-Path $bundleDir "de-noise_$version"
        New-Item -ItemType Directory -Force $dst | Out-Null
        Copy-Item $exe $dst
        Copy-Item (Join-Path $root 'src-tauri\resources\deepfilter') $dst -Recurse
        Copy-Item (Join-Path $root 'src-tauri\resources\purevox') $dst -Recurse
        $zip = Join-Path $bundleDir "de-noise_$version-portable.zip"
        Compress-Archive -Path $dst -DestinationPath $zip -Force
        Write-Host "portable dir: $dst"
        Write-Host "zip: $zip"
    }
}
finally {
    Pop-Location
}
