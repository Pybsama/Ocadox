# The Ocadox phone app (Android)

Ocadox runs on your PC, with your models. This app pairs with it and shows it on your phone:

- **Pair by scanning** the code under Limits > Phone access (or the one `ocadox serve --lan` prints), or paste its link.
- **At home and away.** It tries your home network first, then your PC's Tailscale address if it has one (install Tailscale on both and sign in).
- **Notifications** when a task finishes, stops with an error, waits for you, or wants to run a command.
- It only connects to addresses on your own network or Tailscale, and only Ocadox's page from those addresses can send notifications. Nothing goes through a cloud service.

Press back to return to your list of PCs. The app remembers them; with just one, it goes straight to it when it starts.

Notifications come while the app is open or recently used. Android pauses apps in the background after a while; for messages any time, use Telegram (`ocadox message pair`).

## Install

Download `ocadox-phone.apk` from the [nightly build](https://github.com/kennethyork/Ocadox/releases/tag/nightly) on your phone, open it, and allow your browser to install apps when Android asks.

## Build it yourself

You need the Android SDK and NDK, Java 17, Rust with the Android targets, and the Tauri CLI (`npm install -g @tauri-apps/cli@^2`). Then, in this folder:

```bash
tauri android init
tauri icon ../../ui/icon-512.png
tauri android build --debug --apk --target aarch64
```

For nightlies that install over each other, put a base64 `debug.keystore` in the repository secret `ANDROID_DEBUG_KEYSTORE`; otherwise uninstall the old app before installing a new one.

## What's here

- `ui/`: the app's own screen (your PCs, pairing). Plain HTML, CSS and JavaScript.
- `src-tauri/`: the Tauri shell (notifications and the QR scanner). Its own Cargo workspace, so desktop builds never need it.
- `src-tauri/capabilities/your-pc.json`: which pages may send notifications (home network and Tailscale addresses only).
