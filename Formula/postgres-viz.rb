class PostgresViz < Formula
  desc "Explore PostgreSQL dependencies in an offline viewer"
  homepage "https://github.com/abaltuta/postgres-viz"
  version "0.24.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-arm64.zip"
      sha256 "045617650b5a51fe6914319773126bd7cc32346bfe3b86303cee74425819341f"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-amd64.zip"
      sha256 "00cfef7aba81909ffd2c43bb7abeb83e6d25c6378a519f76e69b94f7ee9d38dd"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-arm64.zip"
      sha256 "75c4d7275d06de021b4d6df36f962579721e61b947e1495e61a1bd43ff74a25d"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-amd64.zip"
      sha256 "192fbc53a5d974a169f2e139fbfc4ab7ffb76253765ed70b39dc8ebea7d59d19"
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
