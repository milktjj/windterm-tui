# frozen_string_literal: true

# Source-build formula for wtui (package/crate name: windterm-tui).
# Replace OWNER with your GitHub username or organization before publishing
# this formula to your homebrew-tap repository.
class Wtui < Formula
  desc "WindTerm-like TUI SSH client with SFTP and encrypted credential vault"
  homepage "https://github.com/OWNER/windterm-tui"
  url "https://github.com/OWNER/windterm-tui/archive/refs/tags/v0.1.0.tar.gz"
  sha256 "REPLACE_WITH_TARBALL_SHA256"
  license "MIT"
  head "https://github.com/OWNER/windterm-tui.git", branch: "master"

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
