# frozen_string_literal: true

class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP, forwarding, proxy and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  version "0.2.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.1/wtui-0.2.1-aarch64-apple-darwin.tar.gz"
      sha256 "08d778c92fb23f22693ad8861d8c714759917c172215b83b2ab146ab95b3d83a"
    else
      url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.1/wtui-0.2.1-x86_64-apple-darwin.tar.gz"
      sha256 "3ca0ffa67659333b0620f7d4746126deed2c9903e62ba62485913d6edafb07f4"
    end
  end

  on_linux do
    url "https://github.com/milktjj/windterm-tui/releases/download/v0.2.1/wtui-0.2.1-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "008055b38e467a2d8ba086f8ad7191d69e80d13eebbaecbb9d7162f6b637c6b3"
  end

  def install
    bin.install "wtui"
  end

  test do
    assert_match "wtui", shell_output("#{bin}/wtui --help")
  end
end
