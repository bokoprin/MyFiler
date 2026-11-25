# MyFiler を既定のファイラーにする（現在のユーザーのみ・管理者権限不要）
#  - フォルダー / ドライブのダブルクリック → MyFiler
#  - Win+E → MyFiler
# 元に戻すには uninstall-default.ps1 を実行する。
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'publish\MyFiler.exe'
if (-not (Test-Path $exe)) {
    Write-Host "先に publish.ps1 を実行してください: $exe が見つかりません" -ForegroundColor Red
    exit 1
}

# 変更前の状態をバックアップ（初回のみ。再実行しても元の状態のバックアップを上書きしない）
$backupDir = Join-Path $PSScriptRoot 'registry-backup'
if (-not (Test-Path $backupDir)) {
    New-Item -ItemType Directory $backupDir | Out-Null
    foreach ($cls in 'Directory', 'Drive') {
        $key = "HKCU\Software\Classes\$cls\shell"
        reg query $key *> $null
        if ($LASTEXITCODE -eq 0) { reg export $key (Join-Path $backupDir "$cls-shell.reg") /y | Out-Null }
    }
    Write-Host "変更前の設定をバックアップしました: $backupDir"
}

# reg.exe は引数の " が消えることがあるため、.NET でレジストリに書く
function Set-RegValue([string]$path, [string]$name, [string]$value) {
    $k = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($path)
    try { $k.SetValue($name, $value) } finally { $k.Close() }
}

$cmd = '"' + $exe + '" "%1"'
foreach ($cls in 'Directory', 'Drive') {
    $base = "Software\Classes\$cls\shell"
    Set-RegValue "$base\MyFiler" '' 'MyFiler で開く'
    Set-RegValue "$base\MyFiler\command" '' $cmd

    # 他に Position=Top の項目があると、既定動詞を指定してもそれらが先頭に割り込んで既定を奪うため、
    # 既定値は空にしつつ MyFiler にも Position=Top を付けて先頭に配置する。
    $hasTop = $false
    $shellKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($base)
    if ($shellKey) {
        try {
            foreach ($sub in $shellKey.GetSubKeyNames()) {
                if ($sub -eq 'MyFiler') { continue }
                $sk = $shellKey.OpenSubKey($sub)
                if ($sk) {
                    try { if ($sk.GetValue('Position') -eq 'Top') { $hasTop = $true; break } }
                    finally { $sk.Close() }
                }
            }
        } finally { $shellKey.Close() }
    }

    if ($hasTop) {
        Set-RegValue "$base\MyFiler" 'Position' 'Top'
        Set-RegValue $base '' ''
    } else {
        Set-RegValue $base '' 'MyFiler'   # 既定の動作（ダブルクリック）を MyFiler に
    }
}

# Win+E
$winE = 'Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command'
Set-RegValue $winE '' ('"' + $exe + '"')
Set-RegValue $winE 'DelegateExecute' ''

Write-Host "MyFiler を既定のファイラーに登録しました。" -ForegroundColor Green
