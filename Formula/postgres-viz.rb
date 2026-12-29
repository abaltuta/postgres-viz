class PostgresViz < Formula
  desc "Explore PostgreSQL dependencies in an offline viewer"
  homepage "https://github.com/abaltuta/postgres-viz"
  version "0.25.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-arm64.zip"
      sha256 "4744cac557bbe74f0d5c4bb4054191d09105793da0552a912108948d8ef9fca0"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-darwin-amd64.zip"
      sha256 "e4f022ce27fba3b022bbfbd40a52aa18e91e517fc0cec08d967736532b99c4be"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-arm64.zip"
      sha256 "99132e572dd26f830172f2a7aeae00355ef7883c72e04d0521e5573a79df969b"
    else
      url "https://github.com/abaltuta/postgres-viz/releases/download/v#{version}/postgres-viz-linux-amd64.zip"
      sha256 "90e80e58502e7be8dd3625ae1f3722beb444807d383aeed12873812115bc7c07"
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
