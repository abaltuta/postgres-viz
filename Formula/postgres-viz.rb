class PostgresViz < Formula
  desc "Explore PostgreSQL dependencies in an offline viewer"
  homepage "https://github.com/abaltuta/postgres-viz"
  version "0.21.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-arm64.zip"
      sha256 "d41f70890f5cc6f07709d16b31f6eb1b1ba8b50df12555832bce2660054831ac"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-amd64.zip"
      sha256 "6ca48afb5e0cc9082f6f5a886850baa7afc3e06b52f6271d813b7510262e9e17"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-arm64.zip"
      sha256 "a2cba32fc177e1116056a7dac5b12fc7b1bfa7b06dfd10bf9b68aadeb93749d8"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-amd64.zip"
      sha256 "24eed3402484abd54c748e21ead9a124e2f4208e883c56be299a09e44185b38c"
    end
  end

  def install
    bin.install "postgres-viz"
    bin.install "postgres-viz-analyzer" if File.exist?("postgres-viz-analyzer")
    pkgshare.install "THIRD-PARTY-NOTICES.txt"
  end

  test do
    assert_match "postgres-viz scan", shell_output("#{bin}/postgres-viz --help 2>&1")
  end
end
