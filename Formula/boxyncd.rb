# Homebrew formula for boxyncd. This repository is its own tap.
#
# The release build rewrites the version line, the four sha256 lines by their
# marker comments and the bottle block between the BOTTLE markers. Keep the
# markers, and keep each url line directly above its sha256 line.
class Boxyncd < Formula
  desc "Bidirectional Box.com file sync daemon"
  homepage "https://github.com/oposs/boxyncd"
  version "0.9.0"
  license "MIT"

  # BOTTLE-START
  # BOTTLE-END

  on_macos do
    on_arm do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # mac-arm
    end
    on_intel do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # mac-x86
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # linux-x86
    end
    on_arm do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # linux-arm
    end
  end

  def install
    bin.install "boxyncd"
    Dir["man/*.[1-9]"].each { |page| (man/"man#{page[-1]}").install page }
    pkgshare.install "config/boxyncd.example.toml"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/boxyncd --version")
  end
end
