# The Classic HID SDK profile

The DualShock 4 block uses the ESP32 Classic Bluetooth HID Host APIs.
Windify's standard Arduino ESP32 SDK leaves that profile disabled, so the
Classic HID SDK is built separately: Arduino ESP32 3.1.3 with
`CONFIG_BT_HID_HOST_ENABLED=y`.

## The SRC Kit ships it as its default toolchain

The SRC Kit uses the ESP32 Dev Module target (`esp32:esp32:esp32`). Link
accepts `esp32` as a short name and preserves any explicit flash size,
partition scheme, and PSRAM options. With the Arduino ESP32 3.1.3 defaults,
the firmware uses 4 MB of flash and leaves PSRAM disabled.

Every SRC Kit build uses the Classic HID SDK. Its toolchain, libraries, and
build cache are stored in the SRC Kit's own Arduino profile directory.

```text
<userdata>/arduino-profiles/windifySRCKit/esp32-classic-hid-3.1.3/
  arduino-cli.yaml
  arduino-data/packages/esp32/hardware/esp32/3.1.3/platform.txt
  esp32/lib/libbt.a
  esp32/sdkconfig          (CONFIG_BT_HID_HOST_ENABLED=y)
```

The `// WINDIFY_COMPILE_PROFILE: ESP32_CLASSIC_HID_3_1_3` marker in the
generated sketch is no longer the switch: the profile is the profile for the
SRC Kit. The marker is still honoured for the other boards.

When the profile is missing, the SRC Kit build stops with a message that
names the directory the profile has to be installed in. The shell falls back
to the shared copy in the tools tree
(`<tools>/Arduino/windify-classic-hid-3.1.3`) when the installer has not
placed the profile in the SRC Kit directory yet.

## Building and installing the profile

This is an internal build step, not something a student has to do.

1. On Linux with the [Espressif library builder prerequisites](https://docs.espressif.com/projects/arduino-esp32/en/latest/lib_builder.html),
   build the SDK into the SRC Kit profile directory:

   ```bash
   bash shell/scripts/build-classic-hid-sdk.sh --target classic --user-data /path/to/userdata
   ```

   `--target generic` builds the SDK into the directory given on the command
   line instead, for the boards that are not the SRC Kit.
2. On each compile host, install the pinned Arduino board platform into the
   profile's own Arduino CLI data directory:

   ```bash
   python shell/scripts/install-classic-hid-profile.py --target classic \
     --user-data /path/to/userdata --arduino-cli /path/to/arduino-cli
   ```

   Run this step using that host's filesystem paths.
3. The installer ships the profile in its tools payload, so a fresh machine
   has DS4 support with no manual step. `prepare-installer-payload.sh`
   archives the profile from `<tools>/Arduino/windify-classic-hid-3.1.3` into
   `classic-hid-profile.7z`.

## The other boards

The Bluefruit pad uses the standard ESP32 Arduino board platform and can be
tested by connecting to **WINDIFY-PAD** in Bluefruit LE Connect, then opening
**Controller** and **Control Pad**. After a DualShock 4 upload, hold **SHARE**
and **PS** until the controller flashes and pairs with the ESP32.

For a board that is not the SRC Kit and that still needs the profile, start
the device-link shell or compile-server with `WINDIFY_ESP32_CLASSIC_HID_PROFILE`
set to the absolute profile directory. The local shell also accepts the
default `Arduino/windify-classic-hid-3.1.3` under its tools directory. The
server default is `/opt/windify/esp32-classic-hid-3.1.3`. For containers,
place the profile inside the container or install it in a volume using the
container path.
