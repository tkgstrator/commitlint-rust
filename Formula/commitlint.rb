class Commitlint < Formula
  desc "Native Conventional Commits message checker"
  homepage "https://github.com/tkgstrator/commitlint-rust"
  version "0.5.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-only-aarch64-apple-darwin.tar.gz"
      sha256 "4556644771a8e2ee067f5dbb27c914f56a5d434e9d6a4c81bf9c977921ab429b"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-only-x86_64-apple-darwin.tar.gz"
      sha256 "1877458d82e155f76012436549091793b11d891cde6c7f326f2a059a456a276e"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-only-aarch64-unknown-linux-musl.tar.gz"
      sha256 "105ba1034ebb12241ea46153be5a5c751ccedf707c9a821d5ce7cc07c7569fca"
    end
    on_intel do
      url "https://github.com/tkgstrator/commitlint-rust/releases/download/v0.5.0/commitlint-only-x86_64-unknown-linux-musl.tar.gz"
      sha256 "56588371eae1012f76eefc4d80ad5d10c2c8108c47b1740b5c79524ee78f6beb"
    end
  end

  def install
    bin.install "commitlint"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/commitlint --version")
    assert_match "Usage:", shell_output("#{bin}/commitlint --help")
    assert_equal "", pipe_output("#{bin}/commitlint", "fix: validate standalone messages\n")
  end
end
