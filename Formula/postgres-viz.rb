class PostgresViz < Formula
  desc "Explore PostgreSQL dependencies in an offline viewer"
  homepage "https://github.com/abaltuta/postgres-viz"
  version "0.2.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-arm64.zip"
      sha256 "edc4a3f180afcffa0940f70a4eff54626a0b6885549328ec5f2c30a807e847e0"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-amd64.zip"
      sha256 "cb98491a529dfaca4e84939b83eba9bec2087d31dc650ab136f39b37146a85f5"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-arm64.zip"
      sha256 "9c64336b68eb93db9a28e2eb6c6cfe1220ed559f919a251fd3883208f1dbe83e"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-amd64.zip"
      sha256 "7a5ed17d4b43851935b6f9e002ef30f39e6dabd9b8f949dd5fefdb1ee51b4d8b"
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
