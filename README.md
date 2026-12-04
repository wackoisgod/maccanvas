<img src="assets/logo.svg" align="right" width="72" alt="MacCanvas screen-and-canvas logo">

# MacCanvas

A lightweight Windows viewer for macOS Screen Sharing.
One portable viewer. No extra DLLs or subscription.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/connections-dark.png">
  <img alt="MacCanvas showing saved Macs and the connection workspace" src="docs/images/connections-light.png">
</picture>

*The app follows the Windows theme. Screenshot uses demonstration machines.*

## Features

- **Sharp scaling:** fit a 4K desktop to your screen without changing the Mac's resolution.
- **Visible cursor:** keep your normal Windows pointer and accessibility size.
- **Easy connections:** searchable Mac list, quick connect, and an animated, collapsible sidebar.
- **Protected logins:** Windows Credential Manager storage; **Windows Hello is mandatory for every saved login**. Saved passwords cannot be displayed.
- **Live statistics:** animated download/upload history, automatic kbps/Mbps units, and an optional FPS counter.
- **HEVC performance modes:** Apple's H.265 stream at up to 30 or 60 FPS, with encrypted control/video, a custom bitrate ceiling, Windows-selected GPU decoding, and a bundled native fallback.
- **Mac audio:** optional HEVC-session playback through your Windows output, with local volume and mute controls.
- **Quality controls:** lossless VNC and JPEG options, maximum update rate, and a VNC bandwidth target, with an in-app comparison guide.
- **Familiar controls:** mouse, keyboard, Windows-sensitive scrolling, full screen, and optional Ctrl-to-Command shortcuts.
- **Glass-inspired appearance:** black/charcoal in dark mode, Apple-style whites and grays in light mode, and system-blue controls. Follows Windows appearance preferences.
- **Easy updates:** checks the official release on launch and prompts before a verified, one-click update and restart.
- **Clipboard and files:** text, links, images, rich text, and file drag and drop in High Performance mode, plus opt-in VNC text sharing and verified SFTP transfers.
- **Local security audit:** structured JSONL evidence, process ancestry, connection history, and file-transfer receipts.

## Install

**Windows 10/11 x64**, PowerShell 5.1+. Run as your normal user:

```powershell
irm https://raw.githubusercontent.com/false00/maccanvas/main/install.ps1 | iex
```

Run the same command to update. The installer verifies SHA-256 digests and creates
Desktop and Start-menu shortcuts. Installed copies repair missing or outdated shortcuts
on launch, including after an in-app update. Use `-NoShortcut` to skip both.
Prefer portable? Download `MacCanvas-windows-x64.exe`
from [Releases](https://github.com/false00/maccanvas/releases/latest) and run it.

When a newer version is available, choose **What's new** to read its release
notes, then **Update & restart** or **Later**.
Disconnect first if a Mac session is active. The app verifies the download and
updates its own executable without changing saved Macs or credentials.
Its folder must be writable. **Check updates** in the sidebar retries the check;
the installer command remains available for manual updates.

**Unsigned application:** only run downloads and remote scripts you trust.
[Read the installer](install.ps1) first. Checksums do not establish publisher trust
or bypass Windows application-control policies.

## Connect

1. On the Mac, enable **System Settings → General → Sharing → Screen Sharing**
   and allow your macOS account.
2. Select **New connection**. Enter the Mac's name, IP/VPN address, and port `5900`.
3. Choose **Mac account** and enter its username/password. Select **Connect to Mac**.
4. To reconnect with Hello, enable **Save login in Credential Manager**.
   Credentials are saved only after a successful login.

A cold connection retries transient network/startup failures up to three times,
after 1, 2, and 4 seconds. Startup retries reuse the credentials from the same
Windows Hello approval, without prompting again. **Cancel** stops retries.
Authentication failures, denied Hello consent, and security-audit failures are
not retried; an exhausted connection still shows its final error.

**VNC password** is for the separate password configured in Screen Sharing,
not the Mac account password; select a lossless VNC mode in **Quality** to use it.
If necessary, use your macOS short username.

Use a VPN for internet access. **Never expose port 5900 publicly.** Standard
Mac VNC screen and input traffic is not encrypted, even with Mac account login.

## Quality and statistics

Open **Quality** before or during a connection. The default is **HEVC / H.265
at up to 60 FPS**, with adaptive bitrate. Existing saved choices are preserved.

Methods are listed in recommended order: **HEVC 60, HEVC 30, Auto, ZRLE, Tight,
Tight + JPEG, Hextile, Zlib, Raw, RRE, CoRRE**, with CopyRect available for VNC.
The in-app guide explains CPU cost, image quality, and illustrative
bandwidth ranges. The Mac can choose a fallback or ignore compression hints.
Choose **30 FPS** for lower decoding load or **60 FPS** for smoother motion.
HEVC uses **Mac account** login and needs a compatible Apple-silicon Mac
running macOS 14 or later and UDP access on the VNC port and the next port
(normally `5900` and `5901`). The default shares the physical desktop at its current
resolution. The optional 1440p virtual desktop also uses macOS Screen Sharing.
Native CPU decoding is bundled; no Windows codec extension is required.

The HEVC presets request different frame-rate ceilings, not fixed bitrates.
Actual FPS depends on the Mac, network, and Windows decoding capacity. The VNC
compression/JPEG and request-bandwidth controls do not apply to HEVC.

For HEVC, enable **Use a manual HEVC bitrate ceiling** and enter any custom
**Mbps** value, such as `0.5`, `25`, or `125.5`. Uncheck it to restore adaptive
defaults. The value is saved and advertised to the Mac for all video network
profiles; it does not change audio bitrate. The wire range is 1 bit/s through
4,294,967,295 bit/s (`0.000001` through `4294.967295` Mbps), with no preset-only
or 60 Mbps application limit. This requests an encoder ceiling, not constant
traffic or a strict packet-level cap: static content uses less bandwidth, bursts
can exceed the average, and the Mac may clamp or reject unsupported rates.

### Client graphics support

| Client GPU | HEVC 4:4:4 decoding | Requirements and verification |
| --- | --- | --- |
| Windows-selected NVIDIA GPU | NVDEC preferred; same-adapter D3D11 fallback | Compatible 8-bit 4:4:4 driver; verified on an RTX 4090 Laptop GPU. No CUDA toolkit required. |
| Intel integrated or discrete GPU | D3D11 through Windows Media Foundation | Compatible 4:4:4 driver and the Windows HEVC decoder component; real 4K pixels and recovery verified on Intel UHD Graphics. |
| AMD integrated or discrete GPU | The same vendor-neutral D3D11 path | Compatible 4:4:4 driver and the Windows HEVC decoder component. Selection/fallback is tested; physical AMD hardware has not been tested for this release. |
| Missing/unsupported hardware decoder | Bundled libde265 CPU fallback | No Windows codec component is required for software decoding; GPU composition/scaling remains available where supported. |

Integrated-only systems are supported; a discrete GPU is not required. Hardware
decoding follows **Windows' default GPU selection**, rather than forcing the
discrete GPU or preferring a GPU vendor. Change the application's preference in
**Windows Settings > System > Display > Graphics** (Let Windows decide, Power
saving, or High performance), then restart MacCanvas. Both hardware backends use
that adapter; if it cannot decode the stream, the bundled software decoder is
used instead of silently switching to another GPU.
Hardware decoding is selected only when the adapter supports the stream format, and D3D11
output must remain decoder-bound AYUV 4:4:4 rather than silently dropping chroma.
HEVC60 is a ceiling, not a 60 FPS guarantee: older GPUs/CPUs, 4K, and slower links
may benefit from the HEVC30 preset. Run `--video-info` to inspect the installed
adapters and decoder components; actual stream negotiation can still fall back.

**Apply** reconnects the current Mac automatically when switching transports or
HEVC presets, or changing the HEVC bitrate ceiling; saved logins require fresh
Windows Hello approval. Other quality changes apply live. H.264 playback is not supported.

An idle HEVC desktop can remain connected at 0 FPS, including when video resumes
after a long pause. Periodic video-port keepalives preserve the UDP/NAT path even
when no new pictures are sent. After an established HEVC session suffers a network/control
interruption or an unrecoverable picture stall, MacCanvas retries continuously,
waiting 1, 2, 4, 8, 16, then at most 30 seconds between attempts. **Cancel** or
**Disconnect** stops retries. Each new saved-login reconnect requires Windows Hello;
its startup retries reuse that approval. Declining consent, authentication failures,
and security-audit failures stop retries rather than repeatedly prompting or
bypassing the security gate.

A bandwidth target paces screen requests; **it is not a guaranteed bitrate cap**.
Bursts can exceed it. Keyboard and mouse input are not throttled.
Traffic measures VNC, HEVC/audio SRTP, and SSH payloads, excluding TCP/UDP/VPN overhead and update checks. FPS counts unique desktop
images submitted for display, not monitor refreshes; idle screens can read 0 FPS.

## Audio

Open the **speaker button** and choose **Enable audio**. The app downloads and
verifies a small, separately licensed AAC converter from the matching official
release. Audio works with compatible **HEVC / H.265** sessions; ordinary VNC
does not carry sound. Enabling or retrying sound reconnects an active HEVC
session automatically, with fresh Hello approval for saved logins.

Viewer-only releases reuse the same verified audio converter, so an installed
component remains available after updating MacCanvas. A new audio download is
needed only when the converter component itself changes or is not installed.
Cached converters remain SHA-256 verified; old copies are not accepted as a
substitute for a genuinely changed component.

Playback follows your Windows output device. Volume and mute are local to
MacCanvas; they do not change the Mac's volume. No microphone audio is captured
or sent. Audio content is never written to logs or media files.

The optional converter uses standard LOAS/WAVE pipes, not a linked viewer codec.
[Source and separate license terms](crates/audio-codec-tool/README.md).

## Clipboard and files

In a High Performance session, the clipboard is shared through Apple's encrypted
Screen Sharing connection by default. Copy and paste with Ctrl+C and Ctrl+V in
the Mac window as usual. Both directions support Unicode text, URLs, PNG images,
and RTF in apps that provide or accept those formats. The toolbar shows
**Clipboard: On** or **Off**; to keep the clipboards separate, open it and clear
**Share clipboard with Mac**. The choice is remembered for all Macs.

For a standard VNC session, click **Copy Mac** to open the Clipboard panel and
enable optional VNC text sharing. Standard VNC supports Latin-1. Unicode
requires a negotiated UTF-8 extension. **Copy Mac** and **Send Windows** in a
standard VNC session also provide encrypted Unicode text access over SSH.
The first action opens
**Clipboard** for SSH authentication; after connecting, the panel closes and
the requested action runs. Later actions reuse the connection without a dialog.
**Send Windows** updates the Mac clipboard; use Ctrl+V in the Mac app to paste.
With **Ctrl shortcuts act as Command** enabled, Ctrl+F, Ctrl+C, and Ctrl+V
send the corresponding Mac Command shortcuts while the remote desktop is focused.
Use **Files** for SFTP file transfers. The standard VNC clipboard panel and Files
share a single SSH connection. Closing either panel keeps that connection open.

For SSH, enable **Remote Login** in the Mac's Sharing settings and verify the SSH
fingerprint before trusting a new Mac. Saved Mac logins require fresh Windows Hello approval.

Send or receive single files without overwriting existing files. Uploads are
SHA-256 checked by reading them back before the final file is created.
In High Performance mode, drag a file from Explorer onto the Mac desktop or
an open Finder folder in MacCanvas. To download, drag a file from Finder out
of MacCanvas and drop it into a Windows Explorer folder.
[Setup and compatibility](docs/sharing.md).

## Saved-login privacy

Passwords never enter profile files or a saved-password display field.
Every [saved-login attempt](docs/images/saved-login.png), including SSH, requires a fresh Hello approval.
If Hello is unavailable or cancelled, the app neither reads nor sends the saved password.
SSH verifies the host key before requesting Hello.
You may instead enter credentials manually; this does not unlock the saved login.
Unsaved credentials stay in zeroizing process memory only while connected, so
stream-mode changes can reconnect without saving them. Disconnecting clears them.

Delete a Mac in the app to remove its saved credential. Saved logins are tied to
their original address. Hello is an app approval gate, not extra vault encryption:
other software running as your Windows user may access generic Windows credentials.

## Security logging

`~\.maccanvas\log.json` is **JSONL: one JSON record per line**.
Open its folder from **About**.

Local evidence includes executable hashes, build details, Windows identity, parent-process
ancestry, network endpoints, Hello/authentication outcomes, updates, and file-transfer
paths, sizes, and SHA-256 receipts. Logs have per-user Windows permissions and bounded rotation.
Passwords, PINs, keystrokes, clipboard contents, and file contents are never logged.

Logs contain sensitive metadata and are **not encrypted or tamper-proof**.
[Logging, retention, and integrity verification](docs/security-logging.md).

## Remove

Close MacCanvas, then:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/false00/maccanvas/main/install.ps1))) -Uninstall
```

The managed application and its Desktop and Start-menu shortcuts are removed. Profiles, credentials, downloaded audio components, and audit logs are
preserved; delete saved Macs in the app first to remove their logins.
For a portable copy, delete the executable.

## Build and credits

Install rustup, Visual Studio C++ Build Tools, and CMake 3.15+, then:

```powershell
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```

The pinned toolchain builds `target\x86_64-pc-windows-msvc\release\maccanvas.exe`.
Rust + Slint with GPU rendering, Windows-selected NVIDIA NVDEC or cross-vendor D3D11
decoding for supported 8-bit HEVC 4:4:4 streams, a bundled libde265 software
fallback, and static Microsoft C runtime. D3D11 decoding uses the installed
Windows HEVC decoder component; NVIDIA NVDEC does not need it or a CUDA toolkit.
Windows releases are built and tested in GitHub Actions.

Check clipboard-button focus, pressed appearance, and separate action counts
without touching either clipboard or connecting to a Mac:

```powershell
cargo test --example clipboard_buttons --locked
cargo run --example clipboard_buttons --locked
```

To reuse the official audio converter in a source build, run this before the
Cargo commands above (requires GitHub CLI). Changed converter inputs select a
fresh source build instead:

```powershell
$audio = .\scripts\Prepare-AudioComponent.ps1
$env:MACCANVAS_AUDIO_COMPONENT = $audio.Path
$env:MACCANVAS_AUDIO_COMPONENT_SHA256 = $audio.Sha256
```

Inspect adapter and decoder capabilities without connecting:

```powershell
cargo run --release -- --video-info
```

For fallback testing, set `$env:MACCANVAS_VIDEO_DECODER = 'software'` before
launching; remove it with `Remove-Item Env:MACCANVAS_VIDEO_DECODER` to return to
automatic selection. `SLINT_BACKEND=winit-software` selects software UI rendering.
Use `MACCANVAS_VIDEO_DECODER=d3d11` to test the Intel/AMD-first D3D11 path on a
hybrid system, or `MACCANVAS_VIDEO_DECODER=nvdec` to test NVIDIA NVDEC only.
Unset the variable or set it to `auto` to follow Windows' GPU selection.

**1440p virtual Mac desktop (experimental)** reconnects and requests a 2560 × 1440
Retina desktop using the Mac's built-in High Performance server. A confirmed virtual
desktop is recorded as `media.hevc.virtual_display.active`. The display command is
documented in [iShareScreen](https://github.com/renegadelink/iShareScreen/blob/main/docs/apple_vnc_rfc.md#109-dynamic-resolution-in-media-mode)
and [OpenScreens](https://github.com/burakgon/OpenScreens/blob/main/docs/apple-screen-sharing-notes.md#virtual-displays).

To compare FFmpeg software decoding, build the optional bridge alongside `maccanvas.exe`
with `scripts/build-ffmpeg-decoder.ps1 -Sdk <FFmpeg-8.x-shared-SDK> -Destination <viewer-folder>`.
Use an x64 Windows shared SDK with `include`, `lib`, and `bin` directories. Launch the
`Launch-FFmpeg.cmd` beside the viewer, or set `MACCANVAS_VIDEO_DECODER=ffmpeg` before launching it.
The viewer labels this session **FFmpeg CPU**, and `--video-info` reports any bridge load error.
The standard single-executable build includes libde265 as its software fallback.

The bridge was tested with the [BtbN FFmpeg builds](https://github.com/BtbN/FFmpeg-Builds/releases)
x64 LGPL shared SDK `ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip` reporting
`n8.1.3-41-ga8029b6528-20261126`, with archive SHA-256
`0543d7bb6126570ead0f5d24d9aa307231d7716802ba06e73594f5030969a231`.

HEVC session logs include five-second rates for assembled, decoded and presented
frames, plus p95 frame spacing, assembly-to-presentation time for software frames,
and the Windows viewport size.

Under **Quality → HEVC color mode**, **Automatic** selects the tested Radeon
8060S HEVC Main hardware path when Windows selects that GPU and MacCanvas can
open the optional FFmpeg bridge. It prefers direct GPU presentation on that
configuration. **Hardware 4:2:0** explicitly requests a single-picture HEVC Main
stream from the Mac's built-in High Performance Screen Sharing. That option
requires the FFmpeg bridge and a Windows GPU with D3D11VA HEVC Main support.
Both show **D3D11 4:2:0** after the hardware decoder produces a frame. Chroma
subsampling can soften colored text. Choose **Standard HEVC** to use the
original HEVC negotiation. Applying a color mode reconnects.

**Scale small FFmpeg windows
before color conversion** applies live to 4:4:4 viewports up to 640,000 pixels.

Windows GPU decoding and color conversion use NVDEC or D3D11. To request
presentation without CPU readback, set `MACCANVAS_GPU_PRESENTATION=shared`
before starting the viewer. MacCanvas requests desktop OpenGL and shares the
D3D11 texture with Slint. If sharing fails, the viewer uses GPU readback and
records `media.hevc.presentation.fallback`. Set `MACCANVAS_GPU_PRESENTATION=readback`
to override automatic sharing. HEVC frames use a bounded
latest-frame pacer, and cached Mac cursor shapes are drawn locally.

Protocol references and prior art: [TigerVNC](https://tigervnc.org/),
RealVNC, TightVNC, the original VNC authors, and
[iShareScreen](https://github.com/renegadelink/iShareScreen) for Apple's
High Performance protocol implementation. Low-latency client rendering patterns
were informed by [Moonlight](https://github.com/moonlight-stream/moonlight-qt).

**Viewer: AGPL-3.0-or-later.** The optional audio converter has separate
[0BSD/Fraunhofer terms](crates/audio-codec-tool/README.md).
Dependency credits: [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)
or `--licenses`.
