# MyFiler (Rust / Win32 ネイティブ) を publish フォルダーにビルドする。
# 使い方:  powershell -ExecutionPolicy Bypass -File publish.ps1
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$running = Get-Process MyFiler -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "MyFiler が起動中です。終了してから実行してください。" -ForegroundColor Yellow
    exit 1
}

cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$pubDir = Join-Path $PSScriptRoot 'publish'
if (-not (Test-Path $pubDir)) { New-Item -ItemType Directory $pubDir | Out-Null }
# 旧 .NET 版の残骸があれば掃除して単一 exe にする
Get-ChildItem $pubDir -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force
Copy-Item (Join-Path $PSScriptRoot 'target\release\MyFiler.exe') (Join-Path $pubDir 'MyFiler.exe') -Force

Write-Host ""
Write-Host "完成: $PSScriptRoot\publish\MyFiler.exe" -ForegroundColor Green
