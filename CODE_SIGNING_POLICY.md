# Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

Status: signing is planned and not active yet. Current releases are not signed. The signing step in
`.github/workflows/release.yml` stays off until the SignPath project is set up.

## What gets signed

Once signing is on, the two release exes are signed: the installer `IsletSetup-<version>.exe` and the
portable `Islet-<version>-portable.exe`. The `islet.exe` and `islet_styler.dll` that the installer puts on
disk, and the copy inside the portable zip, are not signed in this first step. Only files built from this
repository are signed. GitHub Actions builds each release from a tagged commit of
[ksuvar/Islet](https://github.com/ksuvar/Islet). Files built on a personal computer are never signed. Third
party programs are never signed with this certificate.

## Team roles

- Committers and reviewers: [ksuvar](https://github.com/ksuvar)
- Approvers: [ksuvar](https://github.com/ksuvar)

Every signing request is approved by hand. Changes from other people come in as pull requests and are
reviewed before they are merged.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by
the user or the person installing or operating it.

Islet has no telemetry and no account. These features use the network, and each one sends only what its
request needs:

- **Update check:** asks `api.github.com` for the latest Islet release and downloads the setup from GitHub
  when you click Update. You can turn automatic checks off in Settings.
- **Weather and air quality:** asks Open-Meteo for the city or place you enter.
- **Lyrics:** asks LRCLIB for the song title and artist, only while the lyrics drawer is open.
- **Exchange rates:** asks the European Central Bank for its daily rates.
- **Stock and coin ticker:** asks Yahoo Finance for the symbols you add.
- **Stream chat:** reads the public Twitch or YouTube chat of a channel you enter.
- **Web sites you add:** the web tab, launcher entries and browser extensions you add load from the addresses
  you give them.
- **Setup:** on Windows 10 without WebView2, the setup offers to download the Microsoft Edge WebView2 Runtime
  from Microsoft.
- **OBS:** connects to OBS Studio at the address you set, `127.0.0.1` by default.
- **Phone connection (send to phone, PC Deck):** off by default. When you turn it on, Islet runs an
  encrypted (HTTPS) server on your private network at the port set in Settings. Only phones you pair and
  approve can use it.
- **Local only:** the AI agent hooks and the notify endpoint listen on `127.0.0.1`. They do not accept
  connections from other computers.

The privacy policies of these services apply to the requests sent to them:
[GitHub](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement),
[Open-Meteo](https://open-meteo.com/en/terms),
[LRCLIB](https://lrclib.net),
[European Central Bank](https://www.ecb.europa.eu/home/disclaimer/html/index.en.html),
[Yahoo](https://legal.yahoo.com/us/en/yahoo/privacy/index.html),
[Twitch](https://www.twitch.tv/p/legal/privacy-notice/),
[YouTube](https://policies.google.com/privacy),
[Microsoft](https://privacy.microsoft.com/privacystatement).
