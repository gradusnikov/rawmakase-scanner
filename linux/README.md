# RAWmakase Scanner for Linux

**0.4.0-alpha.5 · OpticFilm 8300i only · USB 07b3:181f**

Choose **Fast** for a single pass, **Quality** for two passes with film-aware analog gain or **Archive** for an additional 4× exposure at 1200 or 3600 dpi. Infrared adds a separate pass. Keep the holder still until all passes finish. Previews always use Fast. The new multi-pass modes have been tested on hardware under Windows and still need physical testing on Linux.

The scanner uses faster calibration on a warm start. It samples the lamp four times and checks all three color channels for drift. Cold starts still use one-second intervals.

The app can reuse RGB gain, offset and dark measurements for up to three minutes at the same resolution and USB address. Each reuse requires a fresh lamp and optical black check. The app always measures a fresh white strip and calibrates infrared separately. A cold start, failed scan or cancellation discards the saved measurements. They stay in memory only. Launch with `RAWMAKASE_NO_CALIBRATION_CACHE=1 ./rawmakase-scanner` to measure the dark strip every time.

The experimental driver has completed physical scans on Ubuntu 26.04 with one 8300i. Use alpha.3 or newer for cancellation support. On a warm scanner, alpha.1 could read a stale positioning signal and cut off the bottom of the frame. Check framing and dust alignment with a test frame before starting a roll.

The x86-64 build targets glibc 2.39 or newer, a Wayland or X11 desktop and OpenGL. The file chooser uses the desktop portal. The scanner talks directly to USB through Rust and nusb. Python, SilverFast, QuickScan and SANE are unnecessary.

## Cancelling a scan

Use **Cancel scan** in the bottom bar or press **Esc**. Closing the window also cancels the scan and closes the app once the scanner returns home. Keep the holder still until the scan stops. The driver finishes reading the active pass, discards the frame and skips all remaining passes. This can take most of a pass at high resolution. A parking error leaves the window open with recovery instructions.

On the older alpha.2 build, allow a scan to finish before quitting. Interrupting a pass in that version can leave the carriage away from home. If the motor is idle and the app reports a parking failure, power-cycle the scanner before trying again.

## First run

Download both files from the [Linux pre-release](https://github.com/gradusnikov/rawmakase-scanner/releases/tag/v0.4.0-alpha.5) and run these commands from the download folder.

```sh
sha256sum -c RAWmakase-Scanner-linux-x86_64-0.4.0-alpha.5.tar.gz.sha256
tar -xzf RAWmakase-Scanner-linux-x86_64-0.4.0-alpha.5.tar.gz
cd RAWmakase-Scanner-linux-x86_64-0.4.0-alpha.5
```

Run `./rawmakase-scanner --demo` for a synthetic frame. Leave library import off if you do not want demo images in your catalog.

Power on the 8300i, connect it directly and close other scanning applications. Use a regular user account. Run this command first. It claims and releases the USB interface without sending scanner commands or moving the carriage.

```sh
./rawmakase-scanner --probe
```

If access is denied on a systemd desktop, install the included udev rule. It grants the active local user access to this USB model only. These commands are optional and require administrator access.

```sh
sudo install -m 0644 70-rawmakase-scanner.rules /etc/udev/rules.d/70-rawmakase-scanner.rules
sudo udevadm control --reload-rules
```

Disconnect and reconnect the USB cable, then repeat the probe. In WSL or a VM the scanner must first be attached to the guest via USB passthrough. A native Linux boot is preferable for testing scan timing. Connect only one 8300i.

## First physical test

1. Run `./rawmakase-scanner` from the extracted directory. Turn off **Demo** if it was saved in settings. Check for **8300i · Linux USB (alpha)**.
2. Insert a test frame, choose **48-bit RGB** and click **Preview**. Watch the carriage and listen for unusual noise. If it stalls or grinds, turn off the scanner immediately. Wait for it to park before moving the holder. A preview should return an 864 × 600 image without saving a file.
3. Check orientation, crop, color fringing and brightness against a known scan. **Invert negative** and **Auto Levels** affect only the preview.
4. Save a 600 dpi RGB TIFF, then try 3600 dpi, which should produce 5184 × 3600. Try RGB + IR only after a normal scan parks correctly. Keep the holder still through both passes. Check dust alignment before relying on the infrared channel.
5. On a timeout or unknown carriage position, power-cycle the unit before retrying. To keep a diagnostic log, run `RAWMAKASE_USB_TRACE=1 ./rawmakase-scanner 2>scanner.log`. Review the log for local paths before sharing it.

## Capture and RAWmakase

- The driver offers full frames at 600, 1200, 2400, 3600 and 7200 dpi. At 2400 dpi correction for the staggered sensor leaves 2399 usable rows. A 7200 dpi scan needs substantial memory, particularly with infrared.
- RGB records 16 bits per channel. Monochrome converts a linear RGB capture to a single 16-bit luminance channel. Scanner color response and infrared registration still need measurement.
- TIFF, losslessly compressed TIFF and DNG use the same writers as Windows. RGB + IR runs a separate pass and embeds a full-size infrared plane. DNG infrared processing requires a compatible RAWmakase build.
- To open a saved file, put `rawmakase` on PATH before first launch or use **Locate RAWmakase** to select its executable or AppImage.
- For direct library import, install the included Linux `.rmext` in RAWmakase, enable **Plustek 8300i scans** under **Settings > Photo sources** for the current catalog and keep RAWmakase open. Select **Add to RAWmakase library** and verify the catalog name. Automatic conversion needs editor support for negative processing on source import. Both programs need access to the same user data directory and scan folder.
- If the editor is unavailable the file stays in the destination folder. On RAWmakase 0.13.1 the scanner extension imported the original negative. To convert it, choose Color or B&W and Auto in Develop.

## Hardware checks

On 2026-12-17 the app's USB probe succeeded as a regular user. A command-line test used the driver's preview path and the app's capture and file writers over USB 2.0 at 480 Mbit/s.

| Test | Result |
| --- | --- |
| RGB preview at 600 dpi | 864 × 600 in 20 s |
| Lossless RGB + IR TIFF at 3600 dpi | 5184 × 3600 in 60 s including compression. Both passes parked and RAWmakase's development decoder loaded 18,662,400 infrared samples. |
| Monochrome DNG at 600 dpi | 864 × 600 in 16 s. RAWmakase 0.4.5 on Linux inspected and rendered it. |

The test found a roughly two-row offset in one infrared dust feature at 3600 dpi. Check the removal result at high magnification. RAWmakase 0.13.1 on the desktop imported the TIFF and used the infrared plane for dust removal. The older 0.4.5 CLI rejected the TIFF as an unknown RAW container. Other resolutions and DNG infrared remain unverified on this machine.

On the alpha.3 driver, cancellation at 20% during a 600 dpi RGB + IR job skipped infrared and parked in 4.2 seconds. Cancellation at 70% during a 3600 dpi infrared pass parked in 11.8 seconds. Separate status reads confirmed an idle motor and the home sensor after each test.

## Warm scanner timing

These are individual USB captures on one 8300i with the same film in the holder. Times include parking and exclude file encoding and RAWmakase import. These checks cover one negative and do not establish color accuracy across rolls.

| Capture | alpha.2 | alpha.3 |
| --- | ---: | ---: |
| 600 dpi RGB preview with fresh calibration | 15.67 s | 12.66–12.70 s |
| 600 dpi repeat preview | — | 10.81–10.85 s |
| 3600 dpi RGB + IR with fresh calibration | 51.61 s | 48.63 s |

## Build and tests

From the repository root (the archive includes it under `source/`), use a current stable Rust toolchain, a C compiler and standard Linux development tools.

```sh
cargo test --locked --workspace
cargo build --release --locked --bins
target/release/rawmakase-scanner --probe
```

The optional extension packager is RAWmakase’s `cargo-rawmakase`. On x86-64 Linux, run the following command after building.

```sh
cargo rawmakase package --target linux-x86_64 --program target/release/scanner-source --include RAWmakase-SDK-LICENSE.txt
```

Offline tests simulate a two-pass scan, a jam, short transfers and cancellation. The 1200 and 7200 dpi setup tests compare selected registers to pyopticfilm fixtures. They cannot establish real motor timing, calibration or image quality.

RAWmakase Scanner is licensed under GPL-3.0-or-later. The Linux driver adapts [Candela](https://github.com/horlepiep/candela) and [pyopticfilm](https://github.com/jboneng/pyopticfilm). See `LICENSE` and `linux/opticfilm/NOTICE` in the source tree.
