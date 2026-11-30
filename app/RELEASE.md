# Refile Factory 配布版の作り方

## 1. いつものビルド（インストーラー）

```powershell
cd app
npm install              # 初回だけ（Tauri CLI）
npm run fetch-engine     # 初回と llama.cpp の版を上げたときだけ。app/engine/ に置く
npm run build            # → target/release/bundle/nsis/Refile Factory_<版>_x64-setup.exe
```

- インストール先はユーザーごと（`%LOCALAPPDATA%\Programs\Refile Factory`。設定・履歴・モデルは引き続き `%LOCALAPPDATA%\autoname`）。管理者権限はいらない
- 同梱物: アプリ本体と画面、推論エンジン（llama.cpp `llama-server`。Vulkan 版と CPU 版）
- モデル（3〜7GB）は同梱しない。初回起動時に画面のボタンからダウンロードする
  （保存先は `%LOCALAPPDATA%\autoname\models`。途中から再開でき、SHA-256 で検証する）
- 版を上げるときは `tauri.conf.json` / `Cargo.toml` / `package.json` の version をそろえる

### 推論エンジンの更新

`scripts/fetch-engine.ps1` の `$Tag` と2つの `Sha256` を書き換える。ハッシュは GitHub の
リリース API の `digest` 欄で確かめられる:

```powershell
(Invoke-RestMethod https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/<tag>).assets |
  ? name -match 'bin-win-(vulkan|cpu)-x64\.zip$' | select name, digest
```

起動オプションは `src/engine.rs` の `server_args`。版を上げたら `llama-server --help` で
`--reasoning` `--cache-ram` `--no-webui` がまだあるか確かめる。

### モデルの差し替え

`src/models.rs` の `CATALOG`。サイズとハッシュは Hugging Face の API で取れる:

```powershell
(Invoke-RestMethod https://huggingface.co/api/models/<repo>/tree/main) | select path, size, @{n='sha';e={$_.lfs.oid}}
```

## 2. コード署名（配布前に必須）

署名がないと、ダウンロードした人の画面に SmartScreen の「WindowsによってPCが保護されました」が出る。
次のどちらかの証明書を用意する（どちらも発行に本人・組織の確認があり、ここでは用意できない）。

| 方法 | 目安 | メモ |
|---|---|---|
| Azure Trusted Signing（Artifact Signing） | 月額 約10ドル | 個人・組織とも可（対象国の制限あり）。CI から署名しやすい |
| OV / EV コード署名証明書（DigiCert, Sectigo など） | 年 数百ドル〜 | ハードウェアトークン（USB/HSM）が必要 |

用意できたら `tauri.conf.json` の `bundle.windows` に署名コマンドを入れる。
Azure Trusted Signing の場合の例:

```json
"windows": {
  "signCommand": "trusted-signing-cli -e https://<region>.codesigning.azure.net -a <アカウント> -c <証明書プロファイル> -d autoname %1"
}
```

Tauri が署名するのはアプリ本体とインストーラー。同梱の `engine\*\llama-server.exe` と DLL（llama.cpp の配布物は未署名）は、
`npm run fetch-engine` のあとに同じ証明書で別に署名しておく（未署名のままだと、環境によってはセキュリティソフトに止められやすい）。
署名鍵や Azure の資格情報はリポジトリに入れない。環境変数か CI のシークレットで渡す。

## 3. 自動アップデート（tauri-plugin-updater）

まだ組み込んでいない。必要なのは次の3つで、そろったら組み込む:

1. **更新用の署名鍵**（コード署名とは別物）: `npx tauri signer generate -w <安全な場所>\autoname.key`
   - 公開鍵 → `tauri.conf.json` の `plugins.updater.pubkey`
   - 秘密鍵とパスワード → ビルド時に環境変数 `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（リポジトリに入れない。なくすと既存ユーザーに更新を届けられなくなる）
2. **更新情報を置く場所**: `latest.json` を HTTPS で配れればよい（GitHub Releases が手軽）
3. 組み込み: `tauri-plugin-updater` を追加し、`bundle.createUpdaterArtifacts: true`、
   `plugins.updater.endpoints: ["https://.../latest.json"]`。起動時と1日1回に確認し、
   「新しい版があります」を設定画面とトレイに出す（勝手に再起動はしない）

更新の確認は版番号を取りに行くだけで、ファイルの内容は送らない。設定画面にも「更新の確認」として明記する。

## 4. 配布前の確認

- 開発用の機能（Claude API・candle・試作GUI）は製品ビルドに入っていない（`autoname` を `default-features = false` で使う）
- `target-cpu=native` は使っていない（`.cargo/config.toml`）
- ライセンス: llama.cpp（MIT、`engine/LICENSE-llama.cpp.txt`）、LLVM OpenMP（`LICENSE-LLVM-OpenMP`）、
  Qwen3.5（Apache-2.0。モデルはユーザーが Hugging Face から取得）
