# MyFiler を publish フォルダーにビルドする。
# ReadyToRun（事前コンパイル）で起動を速くしている。
# 使い方:  powershell -ExecutionPolicy Bypass -File publish.ps1
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$running = Get-Process MyFiler -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "MyFiler が起動中です。終了してから実行してください。" -ForegroundColor Yellow
    exit 1
}

dotnet publish -c Release -r win-x64 --self-contained false `
    -p:PublishReadyToRun=true -p:DebugType=none -o publish
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host ""
Write-Host "完成: $PSScriptRoot\publish\MyFiler.exe" -ForegroundColor Green
