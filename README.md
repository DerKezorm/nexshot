# nexshot

<p align="center">
  <img src="data/icons/io.github.derkezorm.nexshot.svg" width="96" alt="">
</p>

<p align="center"><b>Region screenshots and recordings for Linux on Wayland.</b><br>
Press a key, drag over an area or click a window, mark it up, then copy, save or record it.</p>

<p align="center">
  <a href="https://github.com/DerKezorm/nexshot/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/DerKezorm/nexshot"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue"></a>
  <img alt="KDE Plasma, GNOME, Sway, Hyprland" src="https://img.shields.io/badge/desktop-KDE%20%7C%20GNOME%20%7C%20Sway%20%7C%20Hyprland-555">
</p>

![Marking up a capture: numbered steps, a highlighter, an arrow with a note and a pixelated secret](docs/annotate.png)

nexshot freezes the screen while you choose, draws sharp at every display
scale and answers the key in an instant. It is one small native program,
written in Rust, with no Electron and no browser inside.

## What it does

- **Area, window or whole screen.** Drag a rectangle, or click the window
  under the pointer (KDE Plasma, Sway, Hyprland), or the empty desktop for the
  whole screen. The grips on the edges crop the area any time, also after
  drawing.
- **Mark up** with arrows, lines, boxes, ellipses, pen, highlighter, text,
  numbered steps, a magnifier, spotlights, pixelation and blur, in six colours
  and three sizes, with undo and redo. Anything drawn can be picked up again
  with the select tool: moved, resized, recoloured or deleted.
- **Copy** puts the picture on the clipboard only: no file, no window.
  **Save** writes a PNG to your screenshot folder, **Save as…** asks where.
- **Text recognition**: drag over the words you want and copy them as text.
- **QR codes** in the area are read by themselves; a web link opens in the
  browser, anything else is only copied, never run.
- **Video** of the area as MP4, with the computer's sound and the microphone
  if you like. A red frame shows what is recorded.
- **Scrolling capture** for pages and lists taller than the screen: you
  scroll, nexshot stitches the pieces as you go.
- **Pin** a capture on top of all windows, to compare or copy from it.
- **Timer** of 3, 5 or 10 seconds, to open a menu or a tooltip first.
- **Sharp at every scale**: 100 %, 125 %, 175 %, 200 %, mixed across
  monitors; each screen is captured in its real pixel size.
- English and German, and [one file per language](#languages) to add more.

![Text recognition: the words of the first line are marked and ready to copy](docs/text.png)

## Install

Download the package for your system from the
[latest release](https://github.com/DerKezorm/nexshot/releases/latest) and
install it with the command beside it. Each package brings along what nexshot
needs: text recognition with English, GStreamer with its PipeWire plugin and a
video encoder, fonts and the screenshot portal.

| System | Package | Install it with |
| --- | --- | --- |
| Ubuntu 22.04 and newer, Debian 12 and newer, Linux Mint, Pop!_OS | `nexshot_0.2.0_amd64.deb` | `sudo apt install ./nexshot_0.2.0_amd64.deb` |
| Fedora | `nexshot-0.2.0-1.fedora.x86_64.rpm` | `sudo dnf install ./nexshot-0.2.0-1.fedora.x86_64.rpm` |
| openSUSE Tumbleweed | `nexshot-0.2.0-1.suse.x86_64.rpm` | `sudo zypper install --allow-unsigned-rpm ./nexshot-0.2.0-1.suse.x86_64.rpm` |
| Arch Linux, CachyOS, EndeavourOS, Manjaro | `nexshot-0.2.0-1-x86_64.pkg.tar.zst` | `sudo pacman -U ./nexshot-0.2.0-1-x86_64.pkg.tar.zst` |

Run the command in the folder you downloaded the file to (usually
`cd ~/Downloads` first). The packages are for 64-bit PCs (x86_64).

**Fedora, with updates:** instead of the downloaded package, take nexshot from
its [Copr repository](https://copr.fedorainfracloud.org/coprs/derkezorm/nexshot/);
then `sudo dnf upgrade` brings every new release:

```sh
sudo dnf copr enable derkezorm/nexshot
sudo dnf install nexshot
```

**Fedora:** videos need the H.264 encoder from Cisco's `openh264` repository.
It is switched on in Fedora Workstation; elsewhere turn it on with
`sudo dnf config-manager setopt fedora-cisco-openh264.enabled=1` before you
install. Fedora's own `noopenh264` is an empty stand-in that records nothing.

**More languages for text recognition:** English comes with the package. Add
the languages you read, for example German: `tesseract-ocr-deu`
(Debian/Ubuntu), `tesseract-langpack-deu` (Fedora), `tesseract-ocr-traineddata-german`
(openSUSE), `tesseract-data-deu` (Arch).

### After installing

nexshot starts by itself from your next login and then waits in the
background. To use it right away, open **nexshot** from the application menu
(it starts with a capture and stays in the background), or run
`nexshot --daemon`.

**The key** is Meta+Shift+S (Meta is the Windows key). On KDE Plasma and GNOME
nexshot sets it on its first start if no other program has it. On KDE Plasma
Spectacle has it from the start: nexshot then says so once, and *Use for
nexshot* under Settings › Shortcuts takes it over (Spectacle keeps the Print
key). On Sway, Hyprland and niri that page shows the line to put into your
configuration.

`nexshot --check` lists what nexshot found on your system and what is missing.

To update, install the package of the newer release the same way (from
Copr, `sudo dnf upgrade` does it). To remove
nexshot: `sudo apt remove nexshot`, `sudo dnf remove nexshot`,
`sudo zypper remove nexshot` or `sudo pacman -R nexshot`.

## Desktop support

| Desktop | Status |
| --- | --- |
| KDE Plasma 6 | works: KWin's screenshot and screencast interfaces, no prompt; windows found with a short KWin script |
| GNOME | works: the overlay is a full-screen window; screenshots through the portal, which asks once whether apps may take them; video and scrolling capture through the screencast portal, which asks for the screen once and remembers it. No window picking. The recording panel would end up inside the video, so it closes when recording starts: stop with the nexshot key |
| Sway, Hyprland | screenshots, the overlay and window picking work (tested on Sway). Video and scrolling capture go through the screencast portal; xdg-desktop-portal-wlr asks for the output each time with its own chooser. In tests its recordings were unreliable: GStreamer's PipeWire source sometimes waits for frame times far ahead and records nothing. nexshot then ends the recording after a few seconds and says so |
| niri | screenshots should work through the portal, not tested |

Videos are written in one-second fragments, so a recording that is cut off
still plays.

## Use

| Key | Action |
| --- | --- |
| drag | select an area; drag its edges to resize, drag inside to move |
| Enter, Ctrl+C | copy to the clipboard |
| Ctrl+S | save to the screenshot folder |
| Ctrl+Shift+S | save as… |
| Ctrl+R | record the area as a video |
| Ctrl+L | scrolling capture of the area |
| Ctrl+E | send to a nex app (once one is connected) |
| Ctrl+P | pin the picture on screen |
| Ctrl+Z, Ctrl+Y (Ctrl+Shift+Z) | undo, redo |
| V A L R E P M T N Z H X B | the bar's tools, from left to right |
| Del | delete what is chosen with V |
| F | fill on or off: boxes, ellipses, text |
| Shift | squares, circles, lines in steps of 45° |
| mouse wheel | line size while a drawing tool is active |
| Esc, right click | cancel (while drawing or typing: stop that first) |

While typing text, Enter finishes and Shift+Enter starts a new line.

In text mode drag over words to mark them, Ctrl+A marks all, Enter or Ctrl+C
copies the marked text (or all of it if nothing is marked), Esc goes back to
drawing.

## Settings

Open them with the gear button in the overlay or `nexshot --settings`.

<img src="docs/settings.png" width="560" alt="The settings window: folders, file name, timer and language">

They live in `~/.config/nexshot/config.toml`:

```toml
screenshot_dir = "/home/you/Pictures/Screenshots"
video_dir = "/home/you/Videos/Screencasts"
file_name = "Screenshot_%Y-%m-%d_%H-%M-%S"
video_file_name = "Screencast_%Y-%m-%d_%H-%M-%S"
ocr_languages = []  # empty: your desktop's language and English
language = ""        # nexshot's own language, like "de"; empty: your desktop's

[nexapps]
nexnotes = ""        # addresses of connected apps; the keys are in the keyring
nexpaper = ""
nextrans = ""
nextrans_days = 7    # how long a new nextrans drawer stays
```

## Languages

nexshot speaks English and German, and follows your desktop unless you pick a
language under Settings › General. Every language other than English is one
file in [`i18n/`](i18n): a key, then the words, with the English original in a
comment above each line.

To add one, copy `i18n/de.toml` to `i18n/<code>.toml` (the code of the locale,
like `fr` or `pt_BR`), translate the right-hand sides, set `LanguageName` to the
language's own name and build. `cargo test` names any line that is missing or
lost its `{}`. Pull requests with new languages are welcome.

## Sending to nex apps

Optional, and off until you connect an app: nexshot can hand a screenshot to
your own nexnotes,
[nexpaper](https://github.com/DerKezorm/nexpaper) or
[nextrans](https://github.com/DerKezorm/nextrans). Create an API key in the app
(nexnotes: write access, nexpaper: an upload key, nextrans: read and write),
then in nexshot's settings press *Connect…*, enter the address and paste the
key with Ctrl+V. nexshot checks both before it keeps them; the key goes to
your desktop's keyring (Secret Service), or, without one, to
`~/.config/nexshot/keys.toml`, readable only by you.

In the overlay each connected app gets a button with its icon (Ctrl+E picks
one by keyboard); it asks for a title and sends on Enter:

| App | What happens |
| --- | --- |
| nexnotes | a new note in the inbox, with the image |
| nexpaper | a new document in the inbox; leave the title empty and nexpaper suggests one |
| nextrans | pick one of your drawers, or one shared with you for editing, from the list; type to search. A name that is not there yet makes a new drawer, and its guest link goes to the clipboard |

A scroll capture or a video can go the same way: the panel below the region
has the same buttons. A video stops when you press one and stays in your
recordings folder as well; nexpaper takes images only, so it is left out for
videos.

## Building

### From source

Needs Rust (1.85 or newer). For text recognition also `tesseract` with the
language data you need (Arch: `tesseract tesseract-data-eng tesseract-data-deu`,
Debian/Ubuntu: `tesseract-ocr tesseract-ocr-deu`). For video and scrolling
capture GStreamer with its PipeWire plugin; for video also an H.264 encoder,
plus `gst-plugins-good` or `ffmpeg` (Arch:
`gst-plugin-pipewire gst-plugin-va gst-plugins-ugly ffmpeg`; Debian/Ubuntu:
`gstreamer1.0-pipewire gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly`).
nexshot uses the graphics card's encoder when it can. Sound in videos needs an
AAC encoder (Arch: `gst-plugins-bad` or `gst-libav`; Debian/Ubuntu:
`gstreamer1.0-libav`); without one, videos start at once and stay silent.

```sh
./install.sh
```

This puts `nexshot` into `~/.local/bin`, adds a launcher and an autostart
entry, and starts the background instance. `./install.sh uninstall` removes
it again.

### Packages

`packaging/build.sh` builds all four packages in containers (docker; podman
with `DOCKER=podman`), so nothing on the building machine matters; they land
in `dist/`. The Arch package is built with `makepkg` from
[`packaging/arch/PKGBUILD`](packaging/arch/PKGBUILD).
`packaging/test.sh` installs every package in fresh containers of Ubuntu
22.04, 24.04 and 26.04, Debian 12 and 13, Fedora, openSUSE Tumbleweed and
Arch, and checks that it starts, finds its tools, recognises text and records
video.

[`packaging/copr/nexshot.spec`](packaging/copr/nexshot.spec) builds nexshot
from the sources of a release for Fedora Copr (with internet access during
builds, for the crates). For a new release, raise `Version` there, add a line
to its changelog and start a build from the spec's URL.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). The About page in the settings lists the libraries built
into nexshot and their licences; a test keeps that list in step with
`Cargo.toml`.
