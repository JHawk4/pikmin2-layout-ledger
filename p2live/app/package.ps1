# Makes a folder that runs on its own: layout-lens.exe with CaveGen3's game data next to it.
#
#   powershell -File p2live\app\package.ps1 [-Out C:\some\folder]
#
# Double-click layout-lens.exe in that folder. Settings are saved there too, so the folder can
# be copied to another PC. Video files and links also need ffmpeg (and yt-dlp for links) on
# PATH, or ffmpeg.exe / yt-dlp.exe put in the folder's own PATH.
param([string]$Out = "$PSScriptRoot\dist\p2live-app")

$ErrorActionPreference = 'Stop'
cargo build --release --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE -ne 0) { throw "build failed" }

# CaveGen3's data: CAVEGEN3_DATA, or the checkout cargo downloaded for the pinned revision
$data = $env:CAVEGEN3_DATA
if (-not $data) {
    $rev = (Select-String -Path "$PSScriptRoot\Cargo.toml" -Pattern 'CaveGen3", rev = "([0-9a-f]{7})').Matches[0].Groups[1].Value
    $data = Get-ChildItem "$env:USERPROFILE\.cargo\git\checkouts\cavegen3-*\$rev\data" -Directory | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $data -or -not (Test-Path $data)) { throw "CaveGen3 data not found; set CAVEGEN3_DATA" }

New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item "$PSScriptRoot\target\release\layout-lens.exe" $Out -Force
if (Test-Path "$Out\cavegen3-data") { Remove-Item "$Out\cavegen3-data" -Recurse -Force }
Copy-Item $data "$Out\cavegen3-data" -Recurse
Write-Host "packaged: $Out"
