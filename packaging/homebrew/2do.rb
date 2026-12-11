# Homebrew cask for 2DO. Lives in the tap repo github.com/jarope/homebrew-2do
# as Casks/2do.rb, so people can:   brew install jarope/2do/2do
# release.sh --publish updates version + sha256 here and in the tap.
cask "2do" do
  version "0.12.0"
  sha256 "0b3022b81cc6458fcf3f5158b12e35d87cdc566443bcef365b0f35de64018d53"

  url "https://github.com/jarope/2do/releases/download/v#{version}/2DO_#{version}_universal.dmg"
  name "2DO"
  desc "Programme and task tracker on a plain-JSON store you can read and back up"
  homepage "https://github.com/jarope/2do"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on :macos

  app "2DO.app"

  # 2DO isn't notarised (no Apple Developer account, by choice), so let macOS open it
  # without the "can't check it for malicious software" block.
  postflight_steps do
    run "/usr/bin/xattr",
        args:           ["-dr", "com.apple.quarantine", "{{appdir}}/2DO.app"],
        writable_paths: ["2DO.app"],
        writable_base:  :appdir
  end

  # The task store is deliberately NOT zapped: it holds your tasks, and may
  # have been moved anywhere (Preferences → Store). Only app settings go.
  zap trash: [
    "~/Library/Caches/uk.jrpc.twodo",
    "~/Library/Saved Application State/uk.jrpc.twodo.savedState",
    "~/Library/WebKit/uk.jrpc.twodo",
  ]
end
