# 打包与发布说明

本目录存放 `wtui`（crate 名 `windterm-tui`）的 Homebrew 发布元数据与更新脚本，
GitHub Actions 自动构建发布的 workflow 位于 `.github/workflows/release.yml`。

## 占位符：把 OWNER 替换为实际 GitHub 用户名/组织

仓库中的 `Cargo.toml`、`packaging/homebrew-tap/Formula/wtui.rb`、`README.md`
以及更新脚本的默认地址暂时使用 `OWNER` 作为占位符：

- `https://github.com/OWNER/windterm-tui`

发布前必须把 **`OWNER`** 替换为实际的 GitHub 用户名或组织名（例如 `acme`），
否则 homepage / repository / formula 的下载地址都会指向不存在的仓库。
可以手动替换，也可以用脚本同时更新 Formula：

```bash
# 先推送到实际仓库并打 tag v0.1.0
GITHUB_REPO=https://github.com/acme/windterm-tui packaging/update-formula.sh 0.1.0
```

## 发布流程概览

1. 确认 `Cargo.toml` 版本号（当前 `0.1.0`），替换所有 `OWNER` 占位符并提交。
2. 推送 tag（如 `v0.1.0`）；`.github/workflows/release.yml` 会在
   Linux x86_64、macOS x86_64、macOS arm64 上构建并上传
   `wtui-<version>-<target>.tar.gz` 与 `.sha256` 到对应 GitHub Release。
3. 在 `homebrew-tap` 仓库中用 `packaging/update-formula.sh <version> <repo-url>`
   更新 `Formula/wtui.rb` 的 url/sha256 并提交。
4. 用户执行 `brew tap OWNER/tap && brew install wtui` 安装。

Homebrew tap 的详细搭建与验证步骤见 `packaging/homebrew-tap/README.md`。
