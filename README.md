# cmu-re-aa-hud

Android Auto turn-by-turn guidance (Google Maps, Waze) on the factory Mazda head-up display
(Active Driving Display) of a CMU150 head unit. A Revised Store package.

## How it works

The stock Android Auto stack can receive navigation status from the phone, but the firmware
switches it off and registers no callback for it. The package changes three things:

1. `/etc/aap_system_attributes.xml` and `_UCP.xml`: navigation status is subscribed, with maneuver
   codes (`<cluster_type>ENUM</cluster_type>`) instead of turn images.
2. The stock `jciAAPA` service preloads `lib/libaahud.so` (an `<environ_var>` in the system manager
   configuration). The library fills the empty navigation slot of the callback list passed to
   `aap_create_session` and forwards each navigation message, without blocking, as a datagram to
   the daemon. It also reports a session request lost during start-up (262) as "not responding"
   (260), at most twice, so the stock service repeats it. `cmu-re-boot-order` does the same, and the
   system manager loads only one of the two libraries: that of the package installed last. Version
   1.6.3 of that package does not count the attempts made here, so the two do not install together.
3. The daemon `bin/aa-hud` (a system manager process service) maps the phone's maneuver, side,
   roundabout exit, distance and road name to the HUD's maneuver codes and units, and sends them
   to `com.jci.vbs.navi` (`SetHUDDisplayMsgReq`, `SetHUD_Display_Msg2`) as one-way D-Bus calls on
   the service bus. It drives the HUD the same way as the Revised navigation app: the same
   distance rounding and roundabout sections, sends only on change, repeats the shown maneuver
   every 0.5 s, and clears the lanes with the first frame. The HUD is cleared at start, when the
   phone ends guidance and when the car drives on without news from the phone (see below).

The stock Android Auto receiver of this firmware carries no lane guidance, so no lanes are shown.

Protocol references: research-vault `6-vehicle/Android Auto Navigation Status` and
`6-vehicle/Head-Up Display (HUD)`.

## Old guidance

The phone sends nothing while the car stands still, so silence alone does not make guidance old. The
daemon listens to the vehicle speed (`CarSpeedResp` on the service bus) and adds up the distance
driven since the phone's last next-turn or distance message. The HUD is cleared when that distance is more than 100 m plus
half the distance to the maneuver (at most 2 km). The next such message shows the maneuver again.

Time is the backstop: 5 minutes without news while the speed is known, 60 s while it is not. The
allowance is chosen from the steps in which phones show distances, not measured on a drive.

## Layout

```
shim/     libaahud.so: no_std Rust, linked against the unit's glibc 2.11 (symbols GLIBC_2.4 only)
daemon/   aa-hud: Rust, static musl; maneuver mapping and D-Bus messages in src/lib.rs (tested)
pkg/      package manifest and xml-node payloads
tools/    check-abi.sh (artifact gate), mkpkg.sh (package assembly)
```

## Build

Requires Rust (see `rust-toolchain.toml`), zig and cargo-zigbuild, or the `rvp-build` image via `./t.sh`.

```sh
cargo test
cargo zigbuild --release -p aa-hud --target arm-unknown-linux-musleabi
cargo zigbuild --release -p aahud-shim --target arm-unknown-linux-gnueabi.2.17
sh tools/check-abi.sh target/arm-unknown-linux-musleabi/release/aa-hud target/arm-unknown-linux-gnueabi/release/libaahud.so
```

Releases: a `dev/v<version>` tag on `develop` or a `v<version>` tag on `main` builds the package
`cmu-re-aa-hud-<version>.rvp` and attaches it to the GitHub release.

## Requirements

- Firmware 74.00.324A.
- Revised Store 1.14.0 or later (allows the `jciAAPA` preload).
- A HUD with its navigation display enabled in the vehicle settings.

## License

PolyForm Shield 1.0.0, see [`LICENSE`](LICENSE).
