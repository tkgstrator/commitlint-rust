class CommitlintRust < Formula
  desc "Compatible combined lint and Git identity guard distribution"
  homepage "https://github.com/tkgstrator/commitlint-rust"
  version "0.5.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-rust-aarch64-apple-darwin.tar.gz"
      sha256 "9e28d3d1542a85a510949b1ba8a98251a04aa27347b7d5f7f0abb5b8a8d04502"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-rust-x86_64-apple-darwin.tar.gz"
      sha256 "63d68eb885e8e437ec03bc17724116cf102d9c0d08eddcd294635c714cbbb7dc"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-rust-aarch64-unknown-linux-musl.tar.gz"
      sha256 "e6c1178dcc586fab850c399b61f2080db0eca9b980564bfa2a7a964903923a32"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-rust-x86_64-unknown-linux-musl.tar.gz"
      sha256 "1fe84e6c8be2c663c1965efdfad54cedea2b8dc9d44762fc84f2d7eb73bf05ff"
    end
  end

  depends_on "gh"
  depends_on "git"
  conflicts_with "commitguard", because: "both provide the legacy guard command"

  def install
    bin.install "gh-commit-guard"
    bin.install_symlink "gh-commit-guard" => "commitguard"
    bin.install "commitlint" => "commitlint-rust"
  end

  def caveats
    <<~EOS
      This combined compatibility package preserves commands from v0.1.0.
      New installations can choose the independent commitlint and commitguard formulae.
      Guard activation stays explicit: commitguard install
      Finish active history repairs before replacing their installed guard.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/gh-commit-guard version")
    assert_match version.to_s, shell_output("#{bin}/commitguard version")
    assert_match version.to_s, shell_output("#{bin}/commitlint-rust --version")
    assert_match "Usage:", shell_output("#{bin}/commitlint-rust --help")
  end
end
