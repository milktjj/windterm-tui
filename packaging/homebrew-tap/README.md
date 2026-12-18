# Homebrew tap 模板（wtui）

本目录是 Homebrew tap 仓库的模板。`Formula/wtui.rb` 是预编译二进制 Formula：
它从 GitHub Release 下载对应平台的 `wtui` 二进制（crate 名是 `windterm-tui`，二进制名是 `wtui`）。
当前仅提供 Linux x86_64 与 macOS arm64（仅 Apple Silicon）预编译版本；
自 v0.2.3 起不再提供 macOS Intel（x86_64）预编译版本（Intel Mac 会得到明确的报错提示，可自行源码构建）。

> 已配置的仓库为 `milktjj/windterm-tui` 与 `milktjj/homebrew-tap`（若 fork 到其他账号，请相应替换 `OWNER`）。

## 1. 创建 tap 仓库

Homebrew 通过仓库名前缀识别 tap。一般使用以下任一命名：

- `homebrew-tap`（推荐，对应 `brew tap milktjj/tap`）
- `homebrew-wtui`（对应 `brew tap milktjj/wtui`）

在 GitHub 上创建公开仓库 `milktjj/homebrew-tap`，
然后把本目录的 `Formula/wtui.rb` 放到仓库根目录的 `Formula/wtui.rb`：

```bash
git clone https://github.com/milktjj/homebrew-tap.git
mkdir -p homebrew-tap/Formula
cp packaging/homebrew-tap/Formula/wtui.rb homebrew-tap/Formula/wtui.rb
cd homebrew-tap
git add Formula/wtui.rb
git commit -m "wtui 0.1.0"
git push
```

用户执行 `brew tap milktjj/tap` 安装。`Formula/wtui.rb` 里的 `class Wtui` 对应安装/测试命令
`brew install wtui`、`brew test wtui`。

## 2. 替换占位符并计算 sha256

发布 `v0.1.0` tag 并确认 GitHub Actions 已成功构建 Release 后，可以在主仓库用脚本
一次性更新 url、version、sha256（`OWNER` 已替换为 `milktjj`）：

```bash
# 用法：update-formula.sh <version> [repo-url]
# 不传 repo-url 时读取 GITHUB_REPO，最后回退到 https://github.com/milktjj/windterm-tui
packaging/update-formula.sh 0.1.0 https://github.com/milktjj/windterm-tui
# 或者：
GITHUB_REPO=https://github.com/milktjj/windterm-tui packaging/update-formula.sh 0.1.0
```

脚本会：

1. `curl -fsSL` 下载 `https://github.com/milktjj/windterm-tui/archive/refs/tags/v0.1.0.tar.gz`
   到临时目录（失败时给出提示并退出）；
2. 用 `sha256sum` 或 `shasum -a 256` 计算校验和；
3. 就地更新 `packaging/homebrew-tap/Formula/wtui.rb` 中的 `homepage`、`url`、
   `sha256`、`head`（版本号体现在 url 的 tag 路径中）。

也可以手动计算：

```bash
curl -fsSL -o v0.1.0.tar.gz \
  https://github.com/milktjj/windterm-tui/archive/refs/tags/v0.1.0.tar.gz
sha256sum v0.1.0.tar.gz          # Linux
shasum -a 256 v0.1.0.tar.gz      # macOS
```

然后把 `Formula/wtui.rb` 中的 `REPLACE_WITH_TARBALL_SHA256` 替换掉，
并把更新后的 Formula 复制到 `homebrew-tap` 仓库提交推送。
注意：GitHub 自动生成的 `archive/refs/tags/...tar.gz` 可能偶尔重新打包，
若 `brew` 报 checksum 不匹配，重新运行脚本或手动更新 sha256 即可。

## 3. 用户安装

```bash
brew tap milktjj/tap
brew install wtui
```

（若 tap 仓库名为 `homebrew-wtui`，则是 `brew tap milktjj/wtui`。）

升级：

```bash
brew update
brew upgrade wtui
```

卸载：

```bash
brew uninstall wtui
brew untap milktjj/tap
```

## 4. 在 macOS 上本地验证

修改 Formula 后、发布到 tap 之前，建议在本机验证：

```bash
# 语法与元数据严格检查（--new 用于从未进入 homebrew-core 的 formula）
brew audit --strict --new Formula/wtui.rb

# 从本地 Formula 源码构建安装
brew install --build-from-source ./Formula/wtui.rb

# 运行 Formula 中的 test 块（执行 wtui --help 并断言输出包含 "wtui"）
brew test wtui

# 可选：重新安装并检查链接
brew reinstall --build-from-source ./Formula/wtui.rb
brew link --overwrite wtui
```

如果 `brew audit` 提示样式问题（如 `head` 行位置、依赖顺序等），按提示调整；
也可以先运行 `brew style Formula/wtui.rb` 查看 RuboCop 风格问题。

## 5. 以后进入 homebrew-core 的条件

当前 Formula 以源码构建方式托管在个人/组织 tap 中。进入官方 `homebrew-core` 通常需要：

- 项目有一定使用量、持续维护、许可证明确（本项目为 MIT）；
- 提供**稳定版本**的已经构建好的二进制或可从源码可靠构建；homebrew-core 更偏好
  无需重型工具链的预编译产物，Formula 应尽量使用 release 二进制并减少 `depends_on "rust" => :build`；
- 满足 `brew audit --strict --new`、`brew style`、`brew test` 全部通过；
- 遵循 homebrew-core 的命名与 Formula 规范（例如 homepage 指向项目主页、提供 `livecheck`、
  稳定的下载 URL 与许可证，不使用 `head` 的 `master` 分支等，按评审意见调整）；
- 向 `Homebrew/homebrew-core` 提交 PR 并通过自动检查与维护者评审。

在满足这些条件前，使用本 tap 发布即可。
