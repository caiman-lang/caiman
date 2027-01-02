# typed: strict
# frozen_string_literal: true

# Homebrew tap formula, rendered by the release workflow: @@VERSION@@, @@URL_aarch64-macos@@ and
# @@SHA256_aarch64-macos@@ are replaced with the tagged version, the published tarball URL and its
# SHA-256 digest. The formula covers Apple Silicon macOS only; Linux users install the .deb, the
# .rpm or the tarball.
class Caiman < Formula
  desc "Caiman language SDK: compiler front end, standard library and C11 runtime"
  homepage "https://github.com/caiman-lang/caiman"
  version "@@VERSION@@"
  url "@@URL_aarch64-macos@@"
  sha256 "@@SHA256_aarch64-macos@@"
  license "Apache-2.0"
  depends_on arch: :arm64

  def install
    libexec.install Dir["*"]
    bin.install_symlink libexec/"bin/caiman"
  end

  def caveats
    <<~EOS
      The SDK resolves its standard library and C11 runtime from #{libexec}/share/caiman, so no
      environment variable is needed. Building a program also needs a C11 compiler (clang).
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/caiman --version")
  end
end
