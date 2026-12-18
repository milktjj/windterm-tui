# 打包与发布说明

本目录存放 `wtui`（crate 名 `windterm-tui`）的 Homebrew 发布元数据与更新脚本，
GitHub Actions 自动构建发布的 workflow 位于 `.github/workflows/release.yml`。

## 仓库地址

仓库中的 `Cargo.toml`、`packaging/homebrew-tap/Formula/wtui.rb`、`README.md`
以及更新脚本的默认地址使用实际仓库地址（`milktjj/windterm-tui`）。
如 fork 到其他账号，请把 `OWNER` 占位替换为实际用户名/组织名。
可以用脚本同时更新 Formula：

```bash
# 先推送到实际仓库并打 tag v0.1.0
GITHUB_REPO=https://github.com/milktjj/windterm-tui packaging/update-formula.sh 0.1.0
```

## 配置文件位置

安装后默认配置位于 `$XDG_CONFIG_HOME/windterm-tui/`（非空时）或 `$HOME/.config/windterm-tui/`（macOS 同样），
包含 `config.toml`、`vault.bin`；`forwards.toml` 也在同一配置根目录。可用 `--config <PATH>` 指定配置文件
（其父目录作为配置根目录，路径需有非空文件名且不能以 `/` 结尾或指向目录）和 `--vault <PATH>` 显式覆盖凭据库路径。

## 发布流程概览

1. 确认 `Cargo.toml` 版本号（当前 `0.1.0`）并提交。
2. 推送 tag（如 `v0.1.0`）；`.github/workflows/release.yml` 会在
   Linux x86_64（`x86_64-unknown-linux-gnu`）与 macOS arm64（`aarch64-apple-darwin`，仅 Apple Silicon）
   上构建并上传 `wtui-<version>-<target>.tar.gz` 与 `.sha256` 到对应 GitHub Release。
   自 v0.2.3 起停止构建 macOS Intel（`x86_64-apple-darwin`）预编译版本，Intel Mac 可自行源码构建。
3. 在 `homebrew-tap` 仓库中用 `packaging/update-formula.sh <version> <repo-url>`
   更新 `Formula/wtui.rb` 的 url/sha256 并提交。
4. 用户执行 `brew tap milktjj/tap && brew install wtui` 安装。

Homebrew tap 的详细搭建与验证步骤见 `packaging/homebrew-tap/README.md`。
