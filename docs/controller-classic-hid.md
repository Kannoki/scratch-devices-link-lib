# ESP32 NodeMCU Controller compilation

The DualShock 4 block uses the ESP32 Classic Bluetooth HID Host APIs. Windify's
standard Arduino ESP32 SDK leaves that profile disabled. The build helper pins
Arduino ESP32 3.1.3, its ESP-IDF revision, and the Espressif library builder.

1. On Linux with the [Espressif library builder prerequisites](https://docs.espressif.com/projects/arduino-esp32/en/latest/lib_builder.html),
   run `bash shell/scripts/build-classic-hid-sdk.sh /path/to/esp32-classic-hid-3.1.3`.
   The resulting `esp32` SDK directory can be copied to another compile host.
2. On each compile host, run
   `python shell/scripts/install-classic-hid-profile.py /path/to/esp32-classic-hid-3.1.3 --arduino-cli /path/to/arduino-cli`.
   Run this step using that host's filesystem paths. It installs the pinned
   Arduino board platform into the profile's own Arduino CLI data directory.
3. Start the device-link shell or compile-server with
   `WINDIFY_ESP32_CLASSIC_HID_PROFILE` set to the absolute profile directory.
   The local shell also accepts the default `Arduino/windify-classic-hid-3.1.3`
   under its tools directory. The server default is
   `/opt/windify/esp32-classic-hid-3.1.3`. For containers, place the profile
   inside the container or install it in a volume using the container path.

The Bluefruit pad uses the standard ESP32 Arduino board platform and can be
tested by connecting to **WINDIFY-PAD** in Bluefruit LE Connect, then opening
**Controller** and **Control Pad**. After a DualShock 4 upload, hold **SHARE**
and **PS** until the controller flashes and pairs with the ESP32.
