# frozen_string_literal: true

# Source-build formula for wtui (package/crate name: windterm-tui).
# Published in the homebrew-tap repository (github.com/milktjj/homebrew-tap).
class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  url "https://github.com/milktjj/windterm-tui/releases/download/v0.1.0/wtui-0.1.0-src.tar.gz"
  sha256 "f743874854c7da40a9f4c2efed2faf2bbf6f8367f93de4f7f969b8fbf17cc32d"
  license "MIT"
  head "https://github.com/milktjj/windterm-tui.git", branch: "master"

  depends_on "cmake" => :build
  depends_on "pkgconf" => :build
  depends_on "rust" => :build

  def install
    # Crate is named `windterm-tui`; it builds the `wtui` binary
    # (default-run = "wtui"), which std_cargo_args installs into bin.
    system "cargo", "install", *std_cargo_args
  end

  test do
    output = shell_output("#{bin}/wtui --help")
    assert_match "wtui", output
  end
end
