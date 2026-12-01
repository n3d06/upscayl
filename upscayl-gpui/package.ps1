# Builds a portable Windows folder:
#   dist\upscayl-gpui.exe
#   dist\resources\bin\     (upscayl-bin.exe + DLLs from ..\resources\win\bin)
#   dist\resources\models\  (from ..\resources\models)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$dist = Join-Path $PSScriptRoot 'dist'
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force (Join-Path $dist 'resources') | Out-Null

Copy-Item 'target\release\upscayl-gpui.exe' $dist
Copy-Item '..\resources\win\bin' (Join-Path $dist 'resources\bin') -Recurse
Copy-Item '..\resources\models' (Join-Path $dist 'resources\models') -Recurse

Write-Host "Done: $dist"
