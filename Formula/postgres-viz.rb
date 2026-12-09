class PostgresViz < Formula
  desc "Explore PostgreSQL dependencies in an offline viewer"
  homepage "https://github.com/abaltuta/postgres-viz"
  version "0.11.4"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-arm64.zip"
      sha256 "00eecb373d65bfdcc165303f5e1222f3e34235aead0a586548ea07739bfd3a97"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-amd64.zip"
      sha256 "36d452803f4ea4c592b43350406ed06ea191521f03454518bbe9ae87b5dc75cb"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-arm64.zip"
      sha256 "e476f748b489cc62e72f9ede4a60fd0990e0e517c855e502415251a9397b4a08"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-amd64.zip"
      sha256 "dab7d384dd9da4b00c54801fd859c864280c9e8f590bcbf619c1a1cae8e5e37c"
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
