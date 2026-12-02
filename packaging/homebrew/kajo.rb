# The cask the homebrew-kajo tap publishes. packaging/cask.sh fills in the
# sha256 of the release archive.
cask "kajo" do
  version "0.1.0"
  sha256 "SHA256"

  url "https://github.com/yairfalse/kajo/releases/download/v#{version}/kajo-#{version}-macos-arm64.tar.gz"
  name "Kajo"
  desc "Terminal workbench: your shell, and native instruments beside it"
  homepage "https://github.com/yairfalse/kajo"

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "Kajo.app"
  # The command line finds the bundled plugins beside itself.
  binary "kajo"
  binary "kajo-git"
  binary "kajo-workflow"

  caveats <<~EOS
    Kajo is not notarized yet. The first time it is blocked, choose Open Anyway
    in System Settings > Privacy & Security, or clear the download flag:
      xattr -dr com.apple.quarantine #{appdir}/Kajo.app
  EOS
end
