# frozen_string_literal: true

# Source-build formula for wtui (package/crate name: windterm-tui).
# Published in the homebrew-tap repository (github.com/milktjj/homebrew-tap).
class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP and encrypted credential vault"
  homepage "https://github.com/milktjj/windterm-tui"
  url "https://github.com/milktjj/windterm-tui/archive/refs/tags/v0.1.0.tar.gz"
  sha256 "1ed512b926983bd8d569933372cc5ddf00fc55dfb2b7763dc8433f09d9d3d858"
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
