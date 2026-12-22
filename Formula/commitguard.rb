class Commitguard < Formula
  desc "Native Git and gh identity and outgoing commit guard"
  homepage "https://github.com/tkgstrator/commitlint-rust"
  version "0.5.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitguard-aarch64-apple-darwin.tar.gz"
      sha256 "bb846a8785fa0d06e8edc91d775271a90b0260bd35ecce1d7505d82675a1bb64"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitguard-x86_64-apple-darwin.tar.gz"
      sha256 "840dcf504b9173efa196a82c9ab17478b8d9a002f2fd37c52264b13dbe50ccd8"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitguard-aarch64-unknown-linux-musl.tar.gz"
      sha256 "d258a000fa5ead3eb444f2e2f71f00388f0179b36d520e4ae52f5e40be80969f"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitguard-x86_64-unknown-linux-musl.tar.gz"
      sha256 "fdd4bca7f0b2ff65229f3bd67ad9585a44e02336efb31635664dfd0fc9d897ac"
    end
  end

  depends_on "gh"
  depends_on "git"
  conflicts_with "commitlint-rust", because: "both provide the legacy guard command"

  def install
    bin.install "commitguard"
    bin.install_symlink "commitguard" => "gh-commit-guard"
  end

  def caveats
    <<~EOS
      Activate Git guards and Codex/Claude skills explicitly with:
        commitguard install
      Finish active history repairs before replacing their installed guard.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/commitguard version")
    assert_match version.to_s, shell_output("#{bin}/gh-commit-guard version")
  end
end
