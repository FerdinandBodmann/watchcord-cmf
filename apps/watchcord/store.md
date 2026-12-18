Discord on the CMF Watch 3 Pro (and Watch Pro 2), ported from the Wear OS Watchcord.

- **Server ring:** your servers around the edge. Turn the crown and the focused one grows at the top; tap it or
  **Open**. **Messages** opens your DMs. Unread dots and mention badges as in Discord.
- **Channels:** in Discord's order with categories, only the ones your roles can see.
- **Chat:** the crown scrolls, older messages load at the top, new ones arrive every few seconds, "… is typing".
  Messages that mention you have a gold bar.
- **Write:** four quick replies, or type on the keyboard.

## How it works

The watch has no internet. Watchcord asks the **Watchcord relay**, a small program you run on your own computer
that holds your Discord session, through FMC Companion on your phone. Everything between the watch and the relay
is encrypted with the pairing code the relay prints, because the watch's Bluetooth channel can be read by anyone
nearby. Your Discord token stays on your computer.

## Requirements

- Patched firmware and the App Loader from the [firmware shelf](/firmware)
- [FMC Companion](https://github.com/fmctools/companion) on your phone, with Watchcord allowed to reach your relay's
  host (it asks the first time)
- The Watchcord relay on a computer of yours, reachable over HTTPS (setup in its README)

Discord doesn't allow third-party clients on user accounts: using this can get the account flagged or banned.
