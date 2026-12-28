# MyFiler

軽さと安定性を最優先にした、**Rust + Pure Win32 API (`windows-rs`)** 製の Windows 向け 2 画面タブファイラーです。常駐プロセスなしで高速に起動し、単一実行ファイルで動作します。

## ビルドとテスト

```powershell
powershell -ExecutionPolicy Bypass -File publish.ps1
cargo test
```

`publish\MyFiler.exe` が生成されます。開発中にすぐ試す場合は `cargo run` を使用します（`publish.ps1` は起動中の `MyFiler.exe` を上書きできないため、終了してから実行してください）。

## 既定のファイラーにする / 元に戻す

```powershell
powershell -ExecutionPolicy Bypass -File install-default.ps1
powershell -ExecutionPolicy Bypass -File uninstall-default.ps1
```

- 登録すると、フォルダーやドライブのダブルクリックおよび `Win+E` で MyFiler が開きます（現在のユーザー `HKCU` のみ変更・管理者権限不要）。
- 初回登録時に変更前の状態を `registry-backup\` に保存し、解除時に復元します。
- コントロールパネルなどの特殊なフォルダーは標準のエクスプローラーへフォールバックします。

## 主な機能

- **2 画面タブ & フォルダーツリー**
  - 左：フォルダーツリー（お気に入り / デスクトップ / ドキュメント / ダウンロード / ドライブ、スティッキースクロール固定表示対応）
  - 右：2 画面のファイル一覧（左右・上下の切り替え、1 画面表示、タブのドラッグ並べ替え、閉じたタブの復元）
  - 一覧は仮想リスト（`LVS_OWNERDATA`）により数万件でも軽快に描画
- **アーカイブの閲覧・展開（読み取り専用）**
  - `.zip`（`zip` クレート・UTF-8 / Shift_JIS 対応）および `.7z` / `.rar`（Windows 標準 `archiveint.dll`）をフォルダーのように開けます
  - 中のファイルを開く・コピー・ドラッグ・右クリック「フォルダーに展開」に対応（非同期展開・Zip Slip / 展開上限ガード付き）
- **SSH 接続先のフォルダーの操作**
  - アドレスバーに `ssh://接続先/home/ubuntu` と入力（パスを省くとホーム、`ユーザー@接続先:ポート` も可）。`~/.ssh/config` の接続先名と鍵を使用
  - PC との間のコピー・移動、サーバー内のコピー・移動（貼り付け・ドラッグ）、名前の変更、新しいフォルダー・ファイルの作成に対応。同名のファイルは上書き・スキップ・中止を選べる。PC へのコピーは 1 回 4 GiB まで（`Ctrl+C` してほかのアプリへ貼り付ける場合は 200 MiB まで。それより大きいものはドラッグする）
  - 移動で一部の項目を写せなかったときや、写している間に内容が変わったときは、元の項目を消さずに知らせる。上書きすると、元のファイルに設定された ACL は引き継がれない
  - `Delete` はサーバーのごみ箱（`~/.local/share/Trash`、freedesktop.org の規格）へ移動し、`Ctrl+Z` で元に戻せる。右クリックの「サーバーのごみ箱を開く」から元の場所に戻す・空にするを選べる。`Shift+Delete` は確認のうえ完全に削除
  - ファイルを開いて上書き保存すると、自動でサーバーへ送り返す（MyFiler を開いている間だけ。サーバー側も変わっていれば確認し、送っていない変更があれば閉じるときに知らせる）
  - `Ctrl+Alt+N` でサーバー上の Neovim（なければ Vim）、`Ctrl+Alt+T` で SSH のターミナル、右クリックから VS Code（Remote - SSH 拡張機能が必要）を開く
  - `.` で始まる項目は隠しファイル扱い。自動更新はしないので `F5` で更新。フォルダーを指すリンクは、フォルダーごとコピーするときは省く
  - パスワードの入力には非対応。初めての接続先は、先にターミナルで `ssh 接続先` を実行して接続を確認しておく
- **アドレスバーのパンくず表示**
  - 区切りクリックで移動、`›` クリックで子フォルダー一覧メニュー、空き領域クリックで直接入力（`%USERPROFILE%` などの環境変数対応）
- **絞り込み & 検索（`Ctrl+F`）**
  - 部分一致、`*.pdf` 等のワイルドカード、スペース区切り AND 絞り込み
  - 入力停止でインクリメンタル検索、`Enter` で検索実行（結果を別ペインの検索タブに表示）
  - Everything 起動時は IPC（`WM_COPYDATA`）で高速検索、非対応時はマルチスレッド走査
  - 検索オプション（`▾`）：大文字小文字区別 / 正規表現 / ファイル中身検索（grep、`.gz` 展開対応）
- **ファイル操作・元に戻す（`Ctrl+Z`）**
  - Windows 標準 `IFileOperation` による非同期コピー / 移動 / 削除（進捗・確認・ごみ箱対応）
  - SHA-256 フィンガープリント検証付きの安全な Undo（操作後の変更や競合を検出して中止）
  - 切り取り中の半透明表示、エクスプローラー等との双方向ドラッグ＆ドロップ
- **外部ツール連携 & Git/SVN オーバーレイ**
  - `Ctrl+Shift+F` で Everything、`Ctrl+Alt+N` で Neovim、`Ctrl+Alt+T` でターミナル、`Ctrl+Alt+W` で WSL を起動
  - `IShellIconOverlay` による Git/SVN 状態マーク表示（表示メニューからオン／オフ可能）
  - エクスプローラーと同じ右クリックメニュー（表示メニューから軽量独自メニューへ切り替え可能）
- **文字サイズ・ショートカット設定**
  - `50%〜300%` のズームと PerMonitorV2 DPI 対応
  - オプションからキー・修飾付きホイール割り当て、アクティブタブ色、`Everything.exe` / `nvim.exe` パスを設定可能
  - 設定は `%APPDATA%\MyFiler\settings.json` へアトミック保存

## キー操作（初期値）

アプリ内で **F1** を押すと現在の割り当て一覧を確認できます。

| キー | 動作 |
|---|---|
| `Ctrl+Z` | ファイル操作を元に戻す |
| `Ctrl+N` | 現在のフォルダーを新しいウィンドウで開く |
| `Ctrl+F` | 検索・絞り込み欄へ（`Enter` で検索） |
| `Ctrl+Shift+F` | Everything で現在のフォルダー以下を検索 |
| `Ctrl+Alt+N` / `T` / `W` | Neovim / ターミナル / WSL で開く |
| `Ctrl+T` / `Ctrl+W` | 新しいタブ / タブを閉じる |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | 次 / 前のタブ |
| `Ctrl+Shift+T` | 閉じたタブを開く |
| `Tab` | もう一方のペインへ移動 |
| `Backspace` / `Alt+↑` | 上のフォルダーへ |
| `F2` / `Delete` / `Shift+Delete` | 名前変更 / ごみ箱へ削除 / 完全削除 |
| `Esc` | 一覧の選択解除 |
| `Shift+右クリック` | 拡張コンテキストメニュー |

## モジュール構成

| ファイル | 役割 |
|---|---|
| `src/main.rs` | エントリーポイント、引数解析、起動時プリフェッチ |
| `src/main_window.rs` | メインウィンドウ、タブ・ペイン制御、イベント調停、D&D 連携 |
| `src/menu.rs` | メニューバー構築・コマンド ID・チェック状態同期 |
| `src/io_pool.rs` | 短命非同期 I/O タスク用の常駐ワーカースレッドプール |
| `src/parallel_walk.rs` | ワークシェアリング並列 `FindFirstFileExW` ディレクトリ走査エンジン |
| `src/file_pane.rs` | 仮想 ListView ペイン、ソート・絞り込み、ディレクトリ監視、サイズ計算 |
| `src/pane_group.rs` | タブ見出し（`SysTabControl32`）、タブセッション管理 |
| `src/folder_tree.rs` | 左フォルダーツリー、非同期子ノード展開、お気に入り |
| `src/tree_sticky.rs` | フォルダーツリーのスティッキースクロール固定表示 |
| `src/breadcrumb.rs` | パンくずアドレスバー |
| `src/dir_reader.rs` | `FindFirstFileExW` による高速ディレクトリ列挙と先読み |
| `src/remote.rs` | SSH 接続先の一覧取得と PC へのコピー（`ssh.exe` 経由の SFTP） |
| `src/remote/ops.rs` | SSH 接続先への書き込み・削除・ごみ箱 |
| `src/remote/edit.rs` | 開いたファイルの見張りとサーバーへの送り返し |
| `src/progress_dialog.rs` | 標準の進行状況ダイアログ |
| `src/entry.rs` | `FileEntry` モデルと比較ロジック |
| `src/computer.rs` | ドライブ一覧取得と先読み |
| `src/drive_space.rs` | ドライブ空き容量取得・キャッシュ |
| `src/file_ops.rs` | `IFileOperation` 実行、クリップボード（`CF_HDROP`）操作 |
| `src/undo_history.rs` | SHA-256 フィンガープリント検証付き Undo 履歴 |
| `src/drop_rules.rs` | ドラッグ＆ドロップ効果判定規則 |
| `src/zip_support.rs` | ZIP / 7z / RAR 目録キャッシュと安全展開 |
| `src/libarchive.rs` | Windows 標準 `archiveint.dll` の動的ロード・読み取り |
| `src/search.rs` | 再帰検索・grep（UTF-8/UTF-16/Shift_JIS/`.gz` 対応） |
| `src/everything_ipc.rs` | Everything IPC クライアント（`WM_COPYDATA`） |
| `src/icon_cache.rs` | システムアイコン・種類名キャッシュ、オーバーレイ合成 |
| `src/overlay_service.rs` | 専用 STA スレッドによるアイコンオーバーレイ取得 |
| `src/shell_menu.rs` | エクスプローラー右クリックメニュー（`IContextMenu2/3`） |
| `src/shell_worker.rs` | シェル問い合わせ専用 STA ワーカースレッド |
| `src/external_apps.rs` | Everything / Neovim / Terminal / WSL 起動 |
| `src/dialogs.rs` | 名前入力・ショートカット設定・キー一覧・色選択ダイアログ |
| `src/settings.rs` | `settings.json` 読み書き・正規化・アトミック保存 |
| `src/shortcuts.rs` | ショートカット定義・ラベル生成・重複検証 |
| `src/format.rs` | サイズ・日時フォーマット |
| `src/ui_helpers.rs` | DPI スケーリング、フォント、OLE D&D ヘルパー |
| `src/winutil.rs` | Win32 文字列・パス・時刻ユーティリティ |
