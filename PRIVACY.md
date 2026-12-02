# Islet privacy policy

Islet runs on your PC. It has no account, no telemetry, no ads and no analytics. The developer does not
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
- **Web sites you add:** load from the addresses you give them.

The full technical list is in the [code signing policy](CODE_SIGNING_POLICY.md#privacy). The privacy policies of
those services apply to the requests sent to them.

## Children

Islet does not knowingly collect any data from anyone, including children.

## Changes and contact

Changes to this policy are published in this file. Questions: open an issue at
https://github.com/ksuvar/Islet/issues
