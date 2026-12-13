cask "agydesk" do
  version "0.1.0"
  sha256 :no_check

  url "https://github.com/agyapps/agydesk/releases/download/v#{version}/AgyDesk-#{version}-universal.dmg"
  name "AgyDesk"
  desc "Fast desktop file search, persistent index, disk bloat treemap, and duplicate finder"
  homepage "https://github.com/agyapps/agydesk"

  depends_on macos: ">= :monterey"

  app "AgyDesk.app"
  binary "#{appdir}/AgyDesk.app/Contents/MacOS/agydesk"

  zap trash: [
    "~/.config/agydesk",
    "~/Library/Application Support/org.agyapps.agydesk",
    "~/Library/Caches/org.agyapps.agydesk",
  ]
end
