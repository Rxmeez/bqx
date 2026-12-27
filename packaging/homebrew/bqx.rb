class Bqx < Formula
  desc "Fast BigQuery terminal client for power users"
  homepage "https://github.com/Rxmeez/bqx"
  version "{{VERSION}}"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/Rxmeez/bqx/releases/download/{{TAG}}/bqx-aarch64-apple-darwin.tar.gz"
      sha256 "{{SHA_MACOS_ARM64}}"
    end
    on_intel do
      url "https://github.com/Rxmeez/bqx/releases/download/{{TAG}}/bqx-x86_64-apple-darwin.tar.gz"
      sha256 "{{SHA_MACOS_X64}}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Rxmeez/bqx/releases/download/{{TAG}}/bqx-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{{SHA_LINUX_ARM64}}"
    end
    on_intel do
      url "https://github.com/Rxmeez/bqx/releases/download/{{TAG}}/bqx-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{{SHA_LINUX_X64}}"
    end
  end

  def install
    bin.install "bqx"
  end

  test do
    assert_match "bqx", shell_output("#{bin}/bqx --version")
  end
end
