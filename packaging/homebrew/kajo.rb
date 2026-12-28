# The cask the homebrew-kajo tap publishes. packaging/cask.sh fills in the
# sha256 of the release archive.
cask "kajo" do
  version "0.3.0"
  sha256 "SHA256"

  url "https://github.com/yairfalse/kajo/releases/download/v#{version}/kajo-#{version}-macos-arm64.tar.gz"
  name "Kajo"
  desc "Terminal workbench: your shell, and native instruments beside it"
  homepage "https://github.com/yairfalse/kajo"

  depends_on arch: :arm64
  depends_on macos: :sonoma

  app "Kajo.app"
  # The command line finds the bundled plugins, and kajo-host, beside itself.
  binary "kajo"
  binary "kajo-git"
  binary "kajo-workflow"
  binary "kajo-host"

  caveats <<~EOS
    Kajo is not notarized yet, so macOS blocks the app and its kajo commands
    the first time. Clear the download flag on both:
      xattr -dr com.apple.quarantine #{"#{appdir}/Kajo.app".shellescape} #{staged_path.to_s.shellescape}
    or choose Open Anyway in System Settings > Privacy & Security when macOS
    asks. Never choose Move to Trash: it deletes the command.
  EOS
end
