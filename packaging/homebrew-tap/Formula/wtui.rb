# frozen_string_literal: true

class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP, forwarding, proxy and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  version "0.2.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.0/wtui-0.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "9e58dc09ff7e2376709ade407d7737277468946230bc0f688e755743632fad7e"
    else
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.0/wtui-0.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "2210b0cee73327a6123f9085b1fe52178738b8339b461a8c53669d6d6a418abb"
    end
  end

  on_linux do
    url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.0/wtui-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "60c671b658b6c4895aed40c33d9723a1eb355c16f87e7dd3cb415a9ade0dc5d8"
  end

  def install
    bin.install "wtui"
  end

  test do
    assert_match "wtui", shell_output("#{bin}/wtui --help")
  end
end
