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
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.2/wtui-0.2.2-x86_64-apple-darwin.tar.gz"
      sha256 "16de69b59c248e182fb444b1d79126c7b11509b4afb162b29efd549455738ef5"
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
