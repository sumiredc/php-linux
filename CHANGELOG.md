# 変更履歴

版の付け方は [セマンティック バージョニング](https://semver.org/lang/ja/) に従う。v0.x の間は、0.1 → 0.2 のような更新で、互換性のない変更をすることがある。

## v0.1.0

最初の版。ソースだけを公開し、ビルド済みのバイナリは配らない。

### 内容

- `Sandbox::open()` で使い捨ての Linux VM を開き、`exec()`、`writeFile()`、`readFile()` を使う PHP の API。1 回だけ動かす `Sandbox::run()`
- x86_64 と aarch64 の Linux、PHP 8.3 以上 (NTS / ZTS)。CLI、PHP-FPM、FrankenPHP (worker モードを含む) で確認
- KVM、root、常駐するデーモンなしで動くワーカー。VM ごとに別のプロセスで、seccomp と rlimit で権限を絞る
- 期限、出力、プロセス数、メモリの上限と、閉じ忘れた VM の後始末
- 基本イメージ (Alpine) と、Python 入りのイメージを作るスクリプト、イメージの登録
- 計算を速くする JIT (`new Config(jit: true)`)。既定では無効

### 既知の制約

- 安全を保証する物ではない。第三者の監査は受けておらず、長時間の検査は x86_64 だけで、原因を特定できていない時間切れが 1 件ある。[README](README.md#信頼できないコードを動かす前に) を参照
- JIT なしの計算は、ネイティブの数十倍以上遅い ([PRD.md](PRD.md) の §3)
- Packagist には登録していない
- ネットワーク、ホストのディレクトリのマウント、対話的な端末、逐次の入出力、複数 CPU、x86_64 のゲスト、macOS と Windows での実行はない ([PRD.md](PRD.md) の §5.5)
