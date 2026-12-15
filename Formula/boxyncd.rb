# Homebrew formula for boxyncd. This repository is its own tap.
#
# The release build rewrites the version line, the four sha256 lines by their
# marker comments and the bottle block between the BOTTLE markers. Keep the
# markers, and keep each url line directly above its sha256 line.
class Boxyncd < Formula
  desc "Bidirectional Box.com file sync daemon"
  homepage "https://github.com/oposs/boxyncd"
  version "0.10.0"
  license "MIT"

  # BOTTLE-START
  bottle do
    root_url "https://github.com/oposs/boxyncd/releases/download/v0.10.0"
    sha256 cellar: :any_skip_relocation, arm64_big_sur: "97bf89bfa0991f36c8d2876c45a92fc711b5fba0e64ae2a1f78ac7a55eecf43a"
  end
  # BOTTLE-END

  on_macos do
    on_arm do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "b1551e4ae6433fe647c60d6fb8b67e5998426ffebbdf457464c15410aab8944e" # mac-arm
    end
    on_intel do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "31e3d00496c503b945f92f51a2d2f67e09ed7072c2485c906fe3d461353ef08d" # mac-x86
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "0fbb97dc90011c9a67aac5dc2f7ee7a5a7dbed31e10d3a18071a980205943a21" # linux-x86
    end
    on_arm do
      url "https://github.com/oposs/boxyncd/releases/download/v#{version}/boxyncd-#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "291a3086d52ac89c4e070299ec75fab0ec3a9cf42afb4c04b0275608c0d160c2" # linux-arm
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
