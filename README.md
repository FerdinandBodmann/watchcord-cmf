# Watchcord for the CMF Watch 3 Pro

Watchcord rebuilt for the CMF Watch 3 Pro (it runs on the Watch Pro 2 too): the same server ring, channels, DMs and
chat as the Wear OS version, as a `.wp2app` for the FMC App Loader.

The watch has no internet and runs no Android, so the app is split in two:

```
watch app (.wp2app) ──BLE──> FMC Companion (phone) ──HTTPS──> watchcord-relay (your PC) ──> Discord
```

- **`apps/watchcord/`**: the watch app, a crate for [fmctools/apps](https://github.com/fmctools/apps).
- **`relay/`**: the relay. It holds your Discord session (the Wear OS app's `discord.rs`, `gateway.rs` and `net.rs`,
  unchanged) and answers the watch in replies under 2 KB, FMC Companion's limit.
- **`crates/watchcord-wire/`**: the protocol both sides share: packed layouts and AES-SIV sealing.
- **`tools/sim-phone.py`**: a fake phone and relay, to try the app in the SDK's simulator.

> **Heads-up:** Discord doesn't allow third-party clients on user accounts. Using this can get the account flagged
> or banned.

## Security

Anyone in Bluetooth range can read the watch–phone channel. So every request and reply is sealed with AES-SIV,
under a key derived from a 20-character pairing code (100 bits) that the relay makes on its first run. The relay
also refuses replayed requests: each one carries the watch's time and a counter.

Your Discord token stays on the relay. The phone only passes sealed bytes along.

## 1. Run the relay (Arch PC)

```sh
cd relay
cargo build --release
mkdir -p ~/.config/watchcord-relay
echo 'YOUR_DISCORD_TOKEN' > ~/.config/watchcord-relay/token
chmod 600 ~/.config/watchcord-relay/token
./target/release/watchcord-relay
# Watchcord relay for Raya on http://127.0.0.1:8787/w
# Pairing code (type it on the watch): abcd-efgh-ijkl-mnop-qr23
```

The code is kept in `~/.config/watchcord-relay/code`. Delete that file to make a new one, then pair the watch again.

To keep the relay running, use a systemd user service, `~/.config/systemd/user/watchcord-relay.service`:

```ini
[Unit]
Description=Watchcord relay
After=network-online.target

[Service]
ExecStart=%h/watchcord-cmf/relay/target/release/watchcord-relay
Restart=on-failure

[Install]
WantedBy=default.target
```

Then `systemctl --user enable --now watchcord-relay` and `loginctl enable-linger $USER`.

## 2. Give it an HTTPS address

FMC Companion only makes `https://` requests. The relay listens on plain HTTP on localhost, so put a tunnel in
front. The easiest is **Tailscale Funnel**:

```sh
sudo pacman -S tailscale && sudo systemctl enable --now tailscaled && sudo tailscale up
sudo tailscale funnel --bg 8787
# https://<pc-name>.<tailnet>.ts.net/  ->  your relay
```

The watch's address is then `https://<pc-name>.<tailnet>.ts.net/w`. A Cloudflare Tunnel works the same way. Keep the
whole URL under 120 characters.

## 3. Build the watch app on GitHub

1. Push this folder to a GitHub repo of yours. Keep it private if you don't want your tunnel address visible. The
   address is built into the app, but without the pairing code it gets a stranger nothing.
2. Set `RELAY` at the top of `.github/workflows/build.yml` to `https://<pc-name>.<tailnet>.ts.net/w` (or add a
   `WATCHCORD_RELAY` repository secret, which takes precedence).
3. Push, or go to Actions → Build → Run workflow. The workflow builds the app inside fmctools/apps at a pinned
   commit and runs every test. It then commits `build/watchcord.zip` (the `.wp2app`, the relay binary and this
   README) and `build/watchcord.wp2app` to the repo. The relay binary runs on Arch as it is, so you can skip
   `cargo build` in step 1.

To build locally instead:

```sh
git clone https://github.com/fmctools/apps fmc-apps && cd fmc-apps
cp -r ../watchcord-cmf/apps/watchcord apps/
cp -r ../watchcord-cmf/crates/watchcord-wire crates/
printf '\n[profile.release.package.watchcord]\nopt-level = "z"\n' >> apps/Cargo.toml
WATCHCORD_RELAY=https://<pc-name>.<tailnet>.ts.net/w make build APP=watchcord   # -> target/watchcord.wp2app
```

## 4. Install it

On your phone, open the repo's `build/` folder, download `watchcord.wp2app` and install it with FMC Companion.

## 5. Allow it on the phone and pair

1. Open Watchcord on the watch: Apps → Watchcord. It shows the pairing keyboard.
2. Type the relay's code: letters, then **123** for the digits. The dashes don't matter. Then tap **OK**.
3. The first request makes FMC Companion post a notification. In Companion's **Apps** tab → Watchcord, allow
   `http:<pc-name>.<tailnet>.ts.net`. The watch asks again by itself.

## Using it

| Where | What |
|---|---|
| Ring | The crown turns the servers. Tap the top one, or **Open**. **Messages** opens your DMs |
| Channels / DMs | The crown scrolls. Tap a channel. Voice channels and categories don't open |
| Chat | The crown scrolls, and turning past the top loads older messages. **+** writes, **<** goes back, the dots go to the ring |
| Write | Four quick replies, or **Keyboard**. **Send** posts |
| Side button | Back one level; leaves the app from the ring |

## Try it without a watch

In `fmc-apps` after step 3, two terminals:

```sh
WATCHCORD_RELAY=https://relay.test/w make sim APP=watchcord SIM_ARGS='--tcp 7777'
python3 ../watchcord-cmf/tools/sim-phone.py 7777      # pip install cryptography
```

Pair with `abcd efgh ijkl mnop qr23`. The fake phone answers with sample servers, channels and messages and keeps
what you send.

## What it doesn't do (yet)

- **No QR login.** The relay uses a token you paste once.
- **No avatars or images.** Servers and DMs show coloured initials, and attachments show as their file name.
- **New messages arrive by polling** (every 4 s in a chat, 20 s in lists), not pushed. Watch faces and widgets
  don't update while the app is closed.
- **Unread and mention counts start when the relay starts.** Large servers only send live messages for channels
  you've opened since then.
- **Lists are cut at one reply** (about 60 servers or channels with long names).
- **Emoji render as boxes.** The watch font has Latin and Cyrillic only.
- **Publishing to the FMC store** would need the maintainers' approval. Their rules keep message text off the
  Bluetooth channel; this app encrypts it instead.
