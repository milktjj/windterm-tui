# frozen_string_literal: true

class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  version "0.1.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.1.0/wtui-0.1.0-aarch64-apple-darwin.tar.gz"
      sha256 "f993be682784690d7f383ced30868b93a1016cd473dba8e2c1007b34968ce361"
    else
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.1.0/wtui-0.1.0-x86_64-apple-darwin.tar.gz"
      sha256 "edda7baab0c19a665ff18d14363b0bf020e693b931eab80b22f431fbf857a6fd"
    end
  end

  on_linux do
    url "https://github.com/milktjj/windterm-tui/releases/download/v0.1.0/wtui-0.1.0-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "55441338e6af483a33be451ba1a4d46c36b5fbe677d9bf7eb43c876f340dc0ac"
  end

  def install
    bin.install "wtui"
  end

  test do
    assert_match "wtui", shell_output("#{bin}/wtui --help")
  end
end
