# frozen_string_literal: true

class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP, forwarding, proxy and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  version "0.2.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.2/wtui-0.2.2-aarch64-apple-darwin.tar.gz"
      sha256 "fefd537dd173d02d8e966cb678f51bb1dbca4ed0a30f6ac4d62fb2e7ff44f165"
    else
      raise "wtui: macOS Intel (x86_64) builds are no longer provided since this Homebrew formula update (v0.2.2); only Apple Silicon (arm64) is supported. " \
            "wtui: 自当前 Homebrew Formula 更新（v0.2.2）起停止提供 macOS Intel (x86_64) 预编译版本，仅支持 Apple Silicon (arm64)；如仍使用 Intel Mac 请从源码构建（cargo build --release）。"
    end
  end

  on_linux do
    url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.2/wtui-0.2.2-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "a14b970008b88ead1702a996055d5da8aad5fe693dc132a424b52573be9445f3"
  end

  def install
    bin.install "wtui"
  end

  test do
    assert_match "wtui", shell_output("#{bin}/wtui --help")
  end
end
