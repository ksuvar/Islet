# Islet Desktop privacy policy

Islet Desktop (Islet for short) runs on your PC. It has no account, no telemetry, no ads and no analytics. The developer does not
receive any data from Islet.

## What Islet reads on your PC

Islet reads some data so it can show it to you. This data stays on your PC and is never sent to the developer.

- **Notifications:** with your permission, Islet shows your Windows notifications on the island.
- **Clipboard history:** when you turn it on, Islet keeps your recent copied items in a file encrypted for
  your Windows account. Copies from password managers are skipped.
- **Media:** the title, artist and cover of the song or video that is playing.
- **Microphone, camera and screen use:** Islet shows a dot when another app uses them. Islet only opens your
  camera for the camera mirror and your microphone for screen recording, and only when you start them.
- **Location:** only when you choose "Use my location" for weather or air quality.
- **Files:** only the files you drop on the island or open in Islet.
- **AI agent plan limits:** when "Show plan limits in the Agents tab" is on, Islet reads the rate limit
  numbers in Codex's session logs (`.codex\sessions`) while the Agents tab is open, or once a minute if you show
  limits on the closed island. For Claude Code, only if you connect "Claude Code plan limits": its status line
  then sends its whole status data to Islet on `127.0.0.1` each time it updates. That data also holds the
  current folder, the transcript path, the session id and the cost. Islet keeps only the percent used and the
  reset time, in memory, and drops the rest at once. It never reads sign-in data or tokens of these tools.
  While Islet is not running, another program on your PC that listens on the same port could receive this
  data, the same as with the agent hooks.

Settings are stored in `%APPDATA%\Islet\settings.json` and the log in `%APPDATA%\Islet\islet.log`. You can
delete them at any time, or choose "Also delete my settings" when you uninstall Islet.

## What Islet sends over the network

Islet only uses the network for features you use, and each request sends only what it needs:

- **Update check:** asks GitHub for the latest Islet version. You can turn this off in Settings.
- **Weather and air quality:** sends the place you enter, or your approximate coordinates if you chose
  "Use my location", to Open-Meteo.
- **Lyrics:** sends the song title and artist to LRCLIB.
- **Exchange rates:** asks the European Central Bank for its daily rates.
- **Stock and coin ticker:** sends the symbols you add to Yahoo Finance.
- **Stream chat:** reads the public Twitch or YouTube chat of the channel you enter.
- **Web sites you add:** the web tab, launcher entries and browser extensions you add load from the
  addresses you give them.
- **Setup:** on Windows 10 without WebView2, the setup offers to download the Microsoft Edge WebView2 Runtime
  from Microsoft.
- **OBS:** connects to OBS Studio at the address you set, `127.0.0.1` by default.
- **Local only:** the AI agent hooks, the Claude Code status line and the notify endpoint listen on
  `127.0.0.1`. They do not accept connections from other computers.

The privacy policies of these services apply to the requests sent to them:
[GitHub](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement),
[Open-Meteo](https://open-meteo.com/en/terms),
[LRCLIB](https://lrclib.net),
[European Central Bank](https://www.ecb.europa.eu/home/disclaimer/html/index.en.html),
[Yahoo](https://legal.yahoo.com/us/en/yahoo/privacy/index.html),
[Twitch](https://www.twitch.tv/p/legal/privacy-notice/),
[YouTube](https://policies.google.com/privacy),
[Microsoft](https://privacy.microsoft.com/privacystatement).

## Children

Islet does not knowingly collect any data from anyone, including children.

## Changes and contact

Changes to this policy are published in this file. Questions: open an issue at
https://github.com/ksuvar/Islet/issues
