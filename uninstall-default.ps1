# 既定のファイラーを MyFiler にする前の状態に戻す。
$ErrorActionPreference = 'Continue'

foreach ($cls in 'Directory', 'Drive') {
    $base = "HKCU\Software\Classes\$cls\shell"
    reg delete "$base\MyFiler" /f *> $null
    # 既定の動作を消す（バックアップがあれば下で元の値に戻る）
    $cur = (reg query $base /ve 2>$null) -join ' '
    if ($cur -match 'MyFiler') { reg delete $base /ve /f *> $null }
}
reg delete 'HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}' /f *> $null

$backupDir = Join-Path $PSScriptRoot 'registry-backup'
foreach ($cls in 'Directory', 'Drive') {
    $file = Join-Path $backupDir "$cls-shell.reg"
    if (Test-Path $file) {
        reg import $file 2>$null
        Write-Host "復元しました: $file"
    }
}
Write-Host "既定のファイラーを元に戻しました。" -ForegroundColor Green
