# MyFiler

軽さと安定性を最優先にした、自分用の Windows ファイラー（C# / WinForms / .NET 10）。

## ビルドと起動

```
powershell -ExecutionPolicy Bypass -File publish.ps1
```

`publish\MyFiler.exe` ができる。開発中にすぐ試すなら `dotnet run`。
（publish.ps1 は MyFiler を終了してから実行する。起動中は exe を上書きできないため）

## 既定のファイラーにする / 元に戻す

```
powershell -ExecutionPolicy Bypass -File install-default.ps1
powershell -ExecutionPolicy Bypass -File uninstall-default.ps1
```

- 登録すると、フォルダーやドライブのダブルクリックと Win+E で MyFiler が開く。
- 現在のユーザーの設定（HKCU）だけを変更する。管理者権限は不要。
- 初回の登録時に、変更前の設定を `registry-backup\` に保存する。元に戻すと、ここから復元する（以前は Q-Dir が既定だった）。
- MyFiler が起動中なら、同じウィンドウに新しいタブとして開く（ウィンドウは増えない）。
- コントロールパネルなどの特殊なフォルダーは、標準のエクスプローラーで開く。
- 他のアプリの「フォルダーを開く」機能のうち、エクスプローラーを直接呼ぶものは、これまでどおりエクスプローラーで開く。

## 機能

- 左：フォルダーツリー（お気に入り / デスクトップ / ドキュメント / ダウンロード / ドライブ）
- 右：2画面のファイル一覧（左右・上下の切り替え、1画面にもできる）
- **タブ**（左右それぞれ）。閉じたときのタブ構成は次回起動時に復元する
- **ZIP の中を開く**（読み取り専用）
  - ZIP をダブルクリックすると、中をフォルダーのように見られる
  - 中のファイルを開く・コピー・ドラッグ・もう一方のペインへの展開ができる（一時フォルダーに展開して渡す）
  - ZIP を右クリック →「フォルダーに展開」で丸ごと展開できる
  - 日本語のファイル名に対応（Shift_JIS・UTF-8 の両方）
- アドレスバー（環境変数 `%USERPROFILE%` も使える。ファイルのパスを入れるとそのファイルを選択）
- 絞り込み（部分一致、`*.pdf` のようなワイルドカード、スペース区切りで AND）
- コピー / 切り取り / 貼り付け / 削除（ごみ箱へ） / 名前の変更 / 新しいフォルダー
  - エクスプローラーとの間でもコピー＆貼り付けやドラッグ＆ドロップができる
- もう一方のペインへのコピー / 移動（右クリックメニュー）
- フォルダーを監視して自動で更新
- ウィンドウ位置・タブ・並べ替え・お気に入りを保存

キー操作の一覧はアプリ内で **F1** を押すと出る。主なもの：

| キー | 動作 |
|---|---|
| Ctrl+T / Ctrl+W | 新しいタブ / タブを閉じる |
| Ctrl+Tab / Ctrl+Shift+Tab | 次 / 前のタブ |
| Ctrl+Shift+T | 閉じたタブを開く |
| フォルダーを中クリック | 新しいタブで開く |
| タブを中クリック | タブを閉じる |
| Tab | もう一方のペインへ |
| Backspace / Alt+↑ | 上のフォルダー |
| Shift+右クリック | Windows 標準の右クリックメニュー |

## 軽さ・安定性のための設計

| 工夫 | 場所 |
|---|---|
| 一覧は VirtualMode（見えている行だけ作る）なので、数万件でも重くならない | `FilePane.cs` `OnRetrieveVirtualItem` |
| フォルダーの読み込みは別スレッドで行う。遅いドライブでも画面が固まらない | `FilePane.cs` `LoadAsync` |
| 起動時に復元したタブは、表に出るまで読み込まない。裏のタブはフォルダー監視による再読み込みを止める | `PaneGroup.cs`、`FilePane.SetSuspended` |
| ZIP の目録はキャッシュするので、ZIP 内でフォルダーを移動するたびに読み直さない | `ZipSupport.cs` `GetIndex` |
| 多重起動しない（2回目以降の起動は約0.2秒でパスを渡して終了） | `SingleInstance.cs` |
| アイコンは拡張子ごとに1回だけ取得する（実ファイルは読まない） | `IconCache.cs` |
| ネットワークドライブや光学ドライブのラベルは読まない（待たされるため） | `MainForm.cs` `BuildTree` |
| Windows 標準の右クリックメニューは **Shift+右クリック時だけ**使う（他社のシェル拡張が読み込まれ、標準エクスプローラーが落ちる原因になりやすいため） | `ShellContextMenu.cs` |
| 想定外のエラーでも落ちずにメッセージを出し、`%APPDATA%\MyFiler\error.log` に記録する | `Program.cs` |
| コピー・移動・削除は Windows 標準の処理（進捗表示・上書き確認・ごみ箱）を使う | `FileOps.cs` |

## ファイル構成

| ファイル | 役割 |
|---|---|
| `Program.cs` | 起動処理、引数の処理、エラー時のログ出力 |
| `SingleInstance.cs` | 多重起動の防止（2回目以降の起動からパスを受け取る） |
| `MainForm.cs` | メイン画面、メニュー、フォルダーツリー、2画面の切り替え、設定の保存・復元 |
| `PaneGroup.cs` | タブの管理（追加・閉じる・切り替え・復元） |
| `FilePane.cs` | ファイル一覧（1タブ分）：読み込み、並べ替え、絞り込み、キー操作、右クリックメニュー、ドラッグ＆ドロップ |
| `ZipSupport.cs` | ZIP の中の一覧表示と展開 |
| `FileOps.cs` | ファイル操作（開く・コピー・移動・削除・名前変更・プロパティ・クリップボード） |
| `IconCache.cs` | アイコンと種類名のキャッシュ |
| `ShellContextMenu.cs` | Windows 標準の右クリックメニュー |
| `InputDialog.cs` | 名前入力のダイアログ |
| `Settings.cs` | 設定（`%APPDATA%\MyFiler\settings.json`） |
| `NativeMethods.cs` | Windows API の定義 |
| `install-default.ps1` / `uninstall-default.ps1` | 既定のファイラーへの登録 / 解除 |

## 改造するときの目安

- **キー操作を変える / 追加する** → `FilePane.cs` の `ProcessCmdKey`（一覧上のキー）、`MainForm.cs` の `ProcessCmdKey`（タブ操作など画面全体のキー）
- **右クリックメニューに項目を足す** → `FilePane.cs` の `OnMenuOpening`（タブの右クリックは `PaneGroup.cs` の `OnTabsMouseUp`）
- **一覧の列を変える** → `FilePane.cs` の `ColumnTitles` と `OnRetrieveVirtualItem`、並べ替えは `Compare`
- **ツリーに項目を足す** → `MainForm.cs` の `BuildTree`
- **設定項目を足す** → `Settings.cs` にプロパティを追加すると自動で保存される

コードを直したら、MyFiler を終了してから `publish.ps1` を実行する。既定のファイラーとしての登録は exe の場所を指しているので、登録し直す必要はない。

不具合が起きたら `%APPDATA%\MyFiler\error.log` を確認する（Claude に貼れば原因を追いやすい）。

## 未対応（必要になったら追加する候補）

- ZIP 以外の圧縮形式（7z・rar など）、ZIP への書き込み
- タブのドラッグによる並べ替え
- プレビュー表示
- 大きなコピー中も操作できるようにする（現在はコピー中は画面が待ち状態になる）
- 複数ファイルのプロパティ表示
- ダークモード
