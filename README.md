# <img src="assets/scanner.png" width="48" height="48" alt="" align="middle"> RAWmakase Scanner

Scan 35 mm film with the **Plustek OpticFilm 8300i**. Preview the frame, choose TIFF or DNG and save it locally or add it to your [RAWmakase](https://github.com/pch/rawmakase) library. The scanner preserves the original negative for editing in RAWmakase.

**[Linux x86-64 · v0.4.0-alpha.5](https://github.com/gradusnikov/rawmakase-scanner/releases/download/v0.4.0-alpha.5/RAWmakase-Scanner-linux-x86_64-0.4.0-alpha.5.tar.gz)** · [Linux setup and hardware checks](linux/README.md)

**[Windows x64 · v0.4.0-alpha.5](https://github.com/gradusnikov/rawmakase-scanner/releases/download/v0.4.0-alpha.5/RAWmakase-Scanner-win64-0.4.0-alpha.5.zip)** · [Windows pre-release notes](https://github.com/gradusnikov/rawmakase-scanner/releases/tag/v0.4.0-alpha.5) · [Build from source](#build)

![RAWmakase Scanner showing the positive preview of a lifeguard tower on an LA beach with Invert negative and Auto Levels enabled](docs/preview.png)

*An LA beach negative scanned at 5184 × 3600 pixels. The preview shows a positive while the DNG retains the original negative.*

## Compatibility

The [Linux alpha](linux/README.md) uses a native Rust USB driver. A physical 8300i completed a 600 dpi preview, a 600 dpi monochrome DNG and a 3600 dpi RGB + IR TIFF. The instructions below cover Windows.

- **Windows x64 · OpticFilm 8300i only.** Other Plustek 8xxx models are unsupported. Direct USB is the default. It runs the Rust scan engine through Microsoft's USBScan service without loading Plustek ScanAPI or WIA.
- Close other scanning apps before connecting. Direct USB requires no QuickScan Plus, SilverFast, Python or separate Rust runtime.
- RAWmakase is optional for saving files. Use **TIFF · 64-bit RGB + IR** for infrared dust removal with existing RAWmakase builds. [DNG infrared](https://github.com/pch/rawmakase/pull/1633) and [automatic inversion on import](https://github.com/pch/rawmakase/pull/1634) each need editor support.
- This is an independent, unsigned pre-release. Try **Demo** to explore the controls without accessing the scanner.

## Experimental Windows direct USB

Windows must associate the 8300i with `usbscan.sys`. This release does not install or replace drivers. On the test PC, the existing Plustek setup had already configured that association. Automatic setup on a clean Windows installation remains unverified.

**Direct USB** is selected on first launch, even when ScanAPI is installed. Clear the checkbox to use the optional Plustek ScanAPI or WIA compatibility path. The app remembers your choice. Start with `--usbscan` to force Direct USB for one launch. If Direct USB fails, the app displays the error and lets you switch modes.

On Windows, one 8300i using USBScan completed a 600 dpi preview, a 1200 dpi Archive scan and a 3600 dpi Archive TIFF with infrared. A separate status check after the 1200 dpi scan confirmed the head was parked and the motor off. Cancellation still needs physical testing on Windows.

## Scan a frame

1. Connect the scanner, power it on and close other scanning apps. Extract the ZIP and open `rawmakase-scanner.exe`. Turn off **Demo** and check for **8300i · Microsoft USBScan (alpha)**. Select **Refresh** after reconnecting.
2. Insert the holder, choose a format and select **Preview**. The app scans at 600 dpi without saving. Check that the full frame appears and the carriage returns home. For negatives, turn on **Invert negative** and **Auto Levels** above the preview.
3. Choose a folder under **Save to**. For infrared choose **TIFF · 64-bit RGB + IR** at **3600 dpi** (about 151 MiB). For RGB alone choose **TIFF · 48-bit RGB** and **3600 dpi**. This produces a 5184 × 3600 frame of about 107 MiB. The table below lists the TIFF and DNG options.
4. Select **Scan frame**. Wait for the carriage to finish before advancing the holder manually. Scans are numbered from `Frame-0001.tif` or `Frame-0001.dng`. Existing files are never replaced. With Direct USB, **Cancel scan**, **Esc** or closing the window lets the active pass finish so the carriage can park. The app discards the cancelled frame and skips any remaining pass.
5. With library import off, **Open scans in RAWmakase** starts the installed editor with the saved file. If needed, use **Locate RAWmakase** to choose `rawmakase.exe`. The link below the preview can send the last saved file again. To avoid launching a separate window for every exposure, turn off automatic opening and import the finished folder together.

In RAWmakase, open **Develop > Negative**, set **Film** to **Color** or **B&W**, pick a clear film edge if available, crop out the holder, and use **Auto** on the Levels row. For slides leave Negative off. RAWmakase handles the full-resolution edit. Opening a photo in RAWmakase may add its folder to the active catalog.

## Direct USB scan presets (experimental)

| Preset | Visible passes | When to use it |
| --- | --- | --- |
| **Fast** (default) | One | Ordinary scans and all previews |
| **Quality** | Two | Repeated sampling with up to 2× analog gain on weaker channels, useful for the orange mask on color negatives |
| **Archive** | Three | Quality plus a 4× longer exposure for dense areas of the film, at 1200 or 3600 dpi |

Leave the holder still until the scan finishes. Choosing an infrared format adds one separate IR pass. The button shows the total number of passes. At other resolutions, a saved Archive preference temporarily selects Quality. The [8300i timing measurements](https://github.com/jboneng/pyopticfilm/blob/ef05583128f33fe920f61a69ca4d309e9993bb1e/docs/gl128-model-comparison.md) cover long exposures at these two resolutions.

The scanner meters the first frame, then aligns and scales additional samples to the first pass before blending in linear light. It ignores clipped or inconsistent samples and skips passes when alignment or exposure cannot be verified. The preview caption shows which passes contributed. TIFF and DNG contain one merged image, with the original IR plane when requested. Use Fast to keep a single unmerged exposure.

## Preview controls

Choose either option before or after a preview or a full scan. Both update the displayed frame immediately, without moving the scanner. They start off and the app remembers your choices.

- **Invert negative** reverses the tones, including for monochrome scans.
- **Auto Levels** adjusts contrast separately for each channel. With inversion enabled it also compensates for the orange film base. Leave inversion off to try levels on a slide. A nearly blank frame may have too little contrast to adjust.

Clear both boxes to see the original preview. The scanner estimates levels from a small copy of the visible image, ignoring the outer edges and extreme samples. This works locally without RAWmakase or its CLI. The result can differ from RAWmakase’s full development. Neither option changes the saved TIFF, DNG, infrared data or library edits.

**Invert + level on import** in the sidebar separately asks RAWmakase to develop new library photos. It requires a compatible editor.

## Saved settings

The app saves changes as you make them in `%APPDATA%\RAWmakase Scanner\config\settings.json`. It remembers the folder, editor, scan format and depth, resolution, scan preset, TIFF compression, preview controls, RAWmakase options, **Direct USB** and **Demo**. The `--demo` command line switch applies to one launch. If the driver temporarily offers fewer scan modes, your preferred mode returns when it becomes available again.

If the app cannot save, select **Retry** after fixing the reported problem. For damaged settings the app keeps a `settings-invalid-*.json` backup in the same folder and tries to recover the older Windows format. Check the import options after recovery. If recovery fails, the app uses defaults. To reset preferences manually, close the app and rename `settings.json`.

## Output options

| Format | Data saved | When to use it |
| --- | --- | --- |
| TIFF | Visible image with an ICC profile and optional infrared | Use for the existing RAWmakase dust tool. |
| DNG | Uncompressed LinearRaw, with optional infrared | Use for RAW development. Reading the infrared page needs a compatible RAWmakase build. |

Both formats record the resolution and retain 16 bits per channel with Direct USB or ScanAPI. Choose **16-bit Monochrome**, **48-bit RGB** or **64-bit RGB + IR**. The driver determines which options are available. The WIA fallback offers TIFF only.

**Lossless TIFF compression** applies Deflate with horizontal prediction to every page, including the infrared page. It can take longer and the space saved depends on the scan. Leaving it off writes an uncompressed TIFF. Both preserve the same samples.

## Monochrome film

Choose **TIFF · 16-bit Monochrome** or **DNG · 16-bit Monochrome** in Format. Direct USB converts linear RGB to grayscale. ScanAPI uses the Plustek driver's native grayscale mode. They retain one 16-bit sample per pixel. TIFF embeds a linear gray ICC profile. At 3600 dpi a 5184 × 3600 monochrome TIFF takes about 36 MiB. Monochrome scans use one visible-light pass and omit infrared. The WIA fallback offers RGB only.

A negative stays negative in the saved file. In RAWmakase choose **Develop > Negative > Film > B&W**, then **Auto** on the Levels row. The library extension imports grayscale scans in the same way as RGB scans.

## Infrared scans

Choose **TIFF · 64-bit RGB + IR** or **DNG · 64-bit RGB + IR** in Format. **Keep the film still until both passes finish**. Direct USB captures visible light first and infrared second. ScanAPI uses the reverse order. Preview stays RGB-only. A missing or incomplete pass fails the scan before a file is published.

The TIFF follows the SilverFast HDRi page layout. It contains a 48-bit RGB image, a reduced 48-bit RGB preview with `NewSubfileType=1` and a matching full-size 16-bit grayscale infrared plane with `NewSubfileType=4` and BlackIsZero. Direct USB combines the three sensor channels under IR illumination. ScanAPI uses the green CCD line. RAWmakase checks the first page's software prefix to recognize this convention. The tag reads `SilverFast HDRi-compatible TIFF by RAWmakase Scanner`. The app uses its own ICC profile and does not copy proprietary SilverFast metadata.

The DNG stores visible RGB in the first directory. The next directory holds the full-size 16-bit grayscale infrared pass, marked with the private value `NewSubfileType=0x80000000`, `ImageDescription=Infrared` and BlackIsZero. Both directories carry `Software=RAWmakase Scanner`. DNG reserves type 4 for transparency. Other readers may ignore the infrared data or discard it on export. Keep the original file. Choose TIFF if your editor lacks support for this scanner’s DNG infrared page.

The two passes use the same geometry. Mechanical registration can vary slightly. Inspect dust removal at 100% in RAWmakase. Infrared works best with dye-based film. Traditional silver-based black-and-white film can also block infrared.

## Add scans directly to the library

1. Extract the Windows ZIP. Keep the included `.rmext` file intact and keep its filename.
2. Open the desired catalog in RAWmakase. Go to **Preferences > Extensions > Add Extension > From File…** and select `app.rawmakase-scanner.source-0.3.0-windows-x86_64.rmext`. If the 0.3.0 extension is already installed, you only need to update the scanner executable. Review the local extension and install it. An unofficial extension is marked **Not reviewed**.
3. On the **RAWmakase Scanner** extension page, under **Settings > Photo sources**, enable **Plustek 8300i scans** for that catalog. RAWmakase manages this choice separately for each catalog.
4. Keep RAWmakase open. Check **Add to RAWmakase library** in the scanner and verify the catalog name. **Show added scan** selects the new photo in Library or opens it in Develop. Clear it to continue scanning without changing the selection.
5. For negatives, optionally enable **Invert + level on import**. This asks RAWmakase to convert newly imported photos using its Negative panel and Auto Levels. The scanner requests B&W for monochrome scans and Color for RGB scans, including RGB + IR. Choose monochrome when scanning B&W negatives. Leave this option off for slides. The scan file stays untouched.

Automatic conversion needs a RAWmakase build with support for negative conversion on source import. Earlier versions may import the scan without converting it. Check the scanner status and use the Negative panel manually if needed. The conversion starts in the editor after import and may take time. Re-adding an existing photo does not trigger a new conversion.

The extension reports only the finished file to RAWmakase over its photo-source API. The photo stays in **Save to**. Each scan is one import batch. If the catalog is unavailable or changes mid-scan, the file is still saved. Reconnect, check the catalog name and click **Add Frame-… to library** under the preview to retry. A file already in that catalog keeps its existing entry. A demo frame saved with this option enabled also goes into the library.

## Driver and color

With Direct USB turned off, the compatibility path tries the 64-bit Plustek ScanAPI installed at `C:\Program Files (x86)\Plustek\OpticFilm 8300i\ScanApi_x64.dll`. The interface is private. The app checks the DLL's SHA-256 against the version tested here before loading it. The DLL is not redistributed. A driver update or nonstandard install location may disable this path. This program never installs or replaces drivers.

ScanAPI capture uses the positive film source for both slides and negatives, requests 16 bits per channel and supplies identity tone curves. Color TIFF uses a linear RGB ICC profile with sRGB primaries. Color DNG uses a matching D65 color matrix and neutral white balance. This is an assumption about the scanner's response. Sensor linearity and color accuracy have not been calibrated. The utility leaves dust removal to RAWmakase. Multi-exposure is unavailable.

In compatibility mode, if ScanAPI is unavailable, the app tries Windows Image Acquisition (WIA) for the 8300i, including `Film Scanner(A2K)` and USB ID `07B3:181F`. WIA choices depend on the driver and may be limited to 24-bit RGB. The app checks the received depth and retains an embedded ICC profile if present. On the tested PC WIA fails at initialization with `0x80070057`. If you see that error, check the Plustek installation, USB and power, close scanning apps and select **Refresh**.

## Windows trial and verification

With ScanAPI, the 8300i produced a 600 dpi monochrome TIFF and 3600 dpi RGB DNG and RGB + IR TIFF files. Tests with synthetic frames verified monochrome and RGB DNG rendering. A development build of the RAWmakase decoder with scanner DNG support read all 17,915,904 infrared values from both a 5184 × 3456 DNG and a losslessly compressed TIFF. The scanner’s import requests were checked against both the existing and proposed extension protocols.

Start `rawmakase-scanner.exe --demo` or select **Demo** for a synthetic frame. **Save demo frame** writes a numbered `Demo-` file and uses the same RAWmakase handoff. Clear **Demo** to reconnect to hardware.

Earlier hardware tests with ScanAPI completed a real 600 dpi preview. The capture code wrote both RGB and RGB + IR files at 3600 dpi. RAWmakase’s decoder recognized the infrared plane in metadata and loaded 18,662,400 samples. The Windows SDK test used a mock host. A separate test used RAWmakase’s real catalog import code with a temporary catalog and verified duplicate handling. Automatic negative conversion on import and DNG infrared dust removal have not been verified together in an installed editor. Hardware cancellation on Windows and higher resolutions remain unverified.

## License

RAWmakase Scanner is free software under the [GNU General Public License, version 3 or later](LICENSE) (GPL-3.0-or-later). It comes without warranty. The shared USB scan engine adapts Candela and pyopticfilm. See the [driver credits](linux/opticfilm/NOTICE) and [RAWmakase SDK license](RAWmakase-SDK-LICENSE.txt). Third-party components retain their own licenses.

## Build

The standalone Cargo project uses the same egui fork as RAWmakase. With stable Rust, the Windows SDK and the MSVC build tools, run `cargo build --release --locked`. The executable is in `target/release`. Run `cargo test --locked` for the portable tests. Set `SCANNER_SHOTS` to an output folder to render UI screenshots with wgpu. Set `SCANNER_TEST_OUTPUT` to a scratch folder to retain synthetic frames for testing with RAWmakase. Set `SCANNER_FULL_SIZE_OUTPUT` to a scratch folder to generate 3600 dpi RGB + IR test files.

The project also builds `scanner-source.exe`. To rebuild the extension with RAWmakase’s cargo-rawmakase tool on Windows x64, run `cargo rawmakase package --target windows-x86_64 --program target/release/scanner-source.exe --include RAWmakase-SDK-LICENSE.txt`. The extension uses the Rust SDK pinned in Cargo.toml.

### App icon

The editable artwork is in [assets/scanner.svg](assets/scanner.svg). Cargo uses the checked-in PNG for the app window and the multi-size ICO for the Windows executable. To regenerate them after editing the SVG, run these commands from the repository root with Inkscape and ImageMagick installed.

```sh
mkdir -p target
inkscape assets/scanner.svg -w 1024 -o target/scanner-master.png
convert target/scanner-master.png -strip -density 0 -define icon:auto-resize=256,128,96,64,48,40,32,24,20,16 assets/scanner.ico
convert 'assets/scanner.ico[0]' -strip PNG32:assets/scanner.png
```
