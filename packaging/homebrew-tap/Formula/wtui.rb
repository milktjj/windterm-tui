# frozen_string_literal: true

class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP, forwarding, proxy and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  version "0.2.3"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.3/wtui-0.2.3-aarch64-apple-darwin.tar.gz"
      sha256 "0907b19231ebe49477f5dfbd1d4f92162ae3bc03a1b26a2a7f1fe3ea337a3485"
    else
      raise "wtui: macOS Intel (x86_64) builds are no longer provided since this Homebrew formula update (v0.2.3); only Apple Silicon (arm64) is supported. " \
            "wtui: 自当前 Homebrew Formula 更新（v0.2.3）起停止提供 macOS Intel (x86_64) 预编译版本，仅支持 Apple Silicon (arm64)；如仍使用 Intel Mac 请从源码构建（cargo build --release）。"
    end
  end

  on_linux do
    url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.3/wtui-0.2.3-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "2d0e3cc4f5d353862e91704c3ce52c03dc5445fa3ae727a2f09a7d7c7888def8"
  end

  def install
    bin.install "wtui"
  end

  test do
    assert_match "wtui", shell_output("#{bin}/wtui --help")
  end
end
