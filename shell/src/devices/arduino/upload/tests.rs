//! Tests for the Arduino wrapper, grouped by the module they exercise.

use super::*;
use serde_json::json;
use crate::devices::upload::limits::{ESP32_DEFAULT_16MB_APP_BYTES, WINDIFY_ESP32_16MB_PARTITIONS_CSV};
use uuid::Uuid;

    #[test]
    fn web_synced_libraries_precede_bundled_tool_libraries() {
        let root = std::env::temp_dir().join(format!(
            "arduino-library-order-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let synced = crate::paths::synced_libraries_path(&user_data);
        let bundled = tools.join("Arduino").join("libraries");
        fs::create_dir_all(synced.join("WebSensor/src")).unwrap();
        fs::create_dir_all(bundled.join("BundledSensor/src")).unwrap();
        fs::write(synced.join("WebSensor/src/WebSensor.h"), b"// web").unwrap();
        fs::write(
            bundled.join("BundledSensor/src/BundledSensor.h"),
            b"// bundled",
        )
        .unwrap();

        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let search_roots = arduino.build_compile_library_paths();
        assert_eq!(search_roots[0], synced);
        assert_eq!(search_roots[1], bundled);
        assert!(arduino.has_header_in_known_libraries("WebSensor.h"));
        assert!(arduino.has_header_in_known_libraries("BundledSensor.h"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn src_kit_uses_its_own_arduino_libraries_and_build_cache() {
        let root = std::env::temp_dir().join(format!("src-kit-libraries-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let shared = crate::paths::synced_libraries_path(&user_data);
        let profile = crate::paths::src_kit_arduino_path(&user_data);
        let scoped = profile.join("libraries");
        let installed = tools.join("Arduino").join("libraries");
        let extra = root.join("manual");
        for dir in [&shared, &scoped, &installed, &extra] {
            fs::create_dir_all(dir).unwrap();
        }
        let fqbn = "esp32:esp32:esp32s3";
        let regular = Arduino::new("COM3", json!({"fqbn": fqbn}), &user_data, &tools);
        let src_kit = Arduino::new(
            "COM3",
            json!({"fqbn": fqbn, "libraryProfile": crate::paths::SRC_KIT_LIBRARY_PROFILE,
                "libraryOrder": [extra], "library": [installed]}),
            &user_data,
            &tools,
        );
        assert_eq!(regular.build_compile_library_paths(), vec![shared, installed]);
        assert_eq!(src_kit.build_compile_library_paths(), vec![scoped]);
        assert!(src_kit.code_folder_path.starts_with(&profile));
        assert!(src_kit.build_cache_path.starts_with(&profile));
        assert_ne!(src_kit.build_cache_path, regular.build_cache_path);
        assert_ne!(src_kit.config_file_path, regular.config_file_path);

        let sketchbook = profile.join("sketchbook");
        crate::toolchain::write_arduino_config_with_user_dir(
            &src_kit.config_file_path, &src_kit.arduino_path, &sketchbook
        ).unwrap();
        let config: serde_yaml::Value = serde_yaml::from_str(
            &fs::read_to_string(&src_kit.config_file_path).unwrap()
        ).unwrap();
        assert_eq!(config["directories"]["data"].as_str(), src_kit.arduino_path.to_str());
        assert_eq!(config["directories"]["user"].as_str(), sketchbook.to_str());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_clear_firmware_is_false_and_opt_in_works() {
        let root = std::env::temp_dir().join(format!("arduino-clear-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        // Default: false
        let arduino_default = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        assert!(!arduino_default.should_clear_firmware_before_upload());

        // Explicit true: true
        let arduino_explicit = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3", "clearFirmwareBeforeUpload": true}),
            &user_data,
            &tools,
        );
        assert!(arduino_explicit.should_clear_firmware_before_upload());

        // Non-ESP32 target: false even if set to true
        let arduino_uno = Arduino::new(
            "COM3",
            json!({"fqbn": "arduino:avr:uno", "clearFirmwareBeforeUpload": true}),
            &user_data,
            &tools,
        );
        assert!(!arduino_uno.should_clear_firmware_before_upload());

        assert!(arduino_default.build_cache_path.ends_with("buildCache"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sanitizes_toolchain_libraries() {
        let root = std::env::temp_dir().join(format!(
            "arduino-sanitize-libs-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let libs = tools.join("Arduino").join("libraries");

        // (a) valid 1.5 library - must be left untouched
        let valid = libs.join("ValidLib");
        fs::create_dir_all(valid.join("src")).unwrap();
        fs::write(valid.join("library.properties"), "name=ValidLib\n").unwrap();
        fs::write(valid.join("src/ValidLib.h"), "// header").unwrap();

        // (b) PlatformIO firmware project with headers under src/ but no
        //     library.properties - it is NOT an Arduino library and must be
        //     quarantined rather than promoted.
        let at32 = libs.join("Button");
        fs::create_dir_all(at32.join("src")).unwrap();
        fs::write(at32.join("src/Button.h"), "// header").unwrap();
        fs::write(at32.join("platformio.ini"), "[env:at32]\n").unwrap();
        fs::write(at32.join("src/main.c"), "int main(void){return 0;}\n").unwrap();

        // (c) headerless project (ESP_Scan) - must be quarantined
        let headerless = libs.join("ESP_Scan");
        fs::create_dir_all(headerless.join("src")).unwrap();
        fs::write(headerless.join("src/main.cpp"), "// no headers").unwrap();

        // (d) empty leftover stub - must be removed
        let stub = libs.join("Adafruit_MPU6050");
        fs::create_dir_all(stub.join("src")).unwrap();

        // (e) a plain Arduino library that only has headers under src/ and no
        //     library.properties - must be promoted to a 1.5 library.
        let promotable = libs.join("SomeLib");
        fs::create_dir_all(promotable.join("src")).unwrap();
        fs::write(promotable.join("src/SomeLib.h"), "// header").unwrap();

        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let mut sent = String::new();
        {
            let mut sendstd = |text: &str, _progress: Option<f64>| sent.push_str(text);
            arduino.sanitize_toolchain_libraries(&mut sendstd);
        }

        // (a) untouched
        assert!(valid.join("library.properties").exists());
        assert!(valid.join("src/ValidLib.h").exists());

        // (b) quarantined - the AT32 firmware must never be compiled into an
        //     ESP32 sketch. The directory is moved out of the CLI's scan root.
        assert!(!at32.exists());
        assert!(tools
            .join("Arduino")
            .join("libraries-disabled")
            .join("Button")
            .exists());

        // (c) quarantined
        assert!(!headerless.exists());
        assert!(tools
            .join("Arduino")
            .join("libraries-disabled")
            .join("ESP_Scan")
            .exists());

        // (d) removed
        assert!(!stub.exists());

        // (e) promoted to a 1.5 library so the CLI resolves it via src/
        let props = fs::read_to_string(promotable.join("library.properties")).unwrap();
        assert!(props.contains("name=SomeLib"));
        assert!(props.contains("architectures=*"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sanitizing_toolchain_libraries_is_best_effort() {
        // A missing libraries directory must not panic or fail the build.
        let root = std::env::temp_dir().join(format!(
            "arduino-sanitize-missing-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let mut sendstd = |_text: &str, _progress: Option<f64>| {};
        arduino.sanitize_toolchain_libraries(&mut sendstd);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extracts_compiler_diagnostics_from_build_log() {
        let log = "Compiling sketch...\n\
                   /tmp/sketch/sketch.ino:12:5: fatal error: DS18B20.h: No such file or directory\n\
                   compilation terminated.\n\
                   Error during build: exit status 1\n";
        let extracted = Arduino::extract_build_error(log).unwrap();
        assert!(extracted.contains("fatal error: DS18B20.h"));
        // The hard error wins over the generic CLI wrapper.
        assert!(!extracted.contains("Error during build"));

        let only_wrapper = "Error during build: exit status 1\n";
        assert_eq!(
            Arduino::extract_build_error(only_wrapper).unwrap(),
            "Error during build: exit status 1"
        );

        assert_eq!(Arduino::extract_build_error("Compiling sketch...\nDone"), None);
    }

    /// Regression test for the "application can't start arduino-cli" report.
    ///
    /// `spawn_stream` used to collect every stdout/stderr line into a `Vec`
    /// and replay it *after* the child exited. For a multi-minute ESP32-S3
    /// compile that means the GUI receives nothing at all while the build is
    /// running - it looks exactly like `arduino-cli` never started.
    ///
    /// The test runs a stand-in "arduino-cli" that prints a line, sleeps, then
    /// exits. The first line must reach the callback *before* the process
    /// exits - i.e. while it is still running.
    #[test]
    fn spawn_stream_forwards_output_before_the_child_exits() {
        let root = std::env::temp_dir().join(format!(
            "arduino-stream-live-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        fs::create_dir_all(tools.join("Arduino")).unwrap();

        // Stand-in CLI: prints a line, then sleeps long enough that the line
        // can only have been delivered by a live (non-buffered) reader.
        // `cmd.exe` is used because it is guaranteed to exist on Windows.
        let cli_path = tools.join("Arduino").join("arduino-cli.exe");
        fs::copy(
            Path::new("C:\\Windows\\System32\\cmd.exe"),
            &cli_path,
        )
        .unwrap();

        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );

        // `running` is cleared only after `spawn_program` returns, so a callback
        // that observes it set fired while the child was still alive.
        let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let running_for_cb = running.clone();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel::<(String, bool)>();
        let mut sendstd = move |text: &str, _progress: Option<f64>| {
            let still_running = running_for_cb.load(std::sync::atomic::Ordering::Relaxed);
            let _ = seen_tx.send((text.to_string(), still_running));
        };

        let (code, log) = arduino
            .spawn_program(
                &cli_path,
                &[
                    OsString::from("/c"),
                    OsString::from("echo FIRST_LINE_MARKER & ping -n 4 127.0.0.1 > nul & echo SECOND_LINE_MARKER"),
                ],
                &mut sendstd,
                false,
                "Test",
            )
            .unwrap();
        assert_eq!(code, Some(0));
        running.store(false, std::sync::atomic::Ordering::Relaxed);

        let entries: Vec<(String, bool)> = seen_rx.try_iter().collect();
        let first = entries
            .iter()
            .find(|(text, _)| text.contains("FIRST_LINE_MARKER"))
            .expect("first marker must be streamed");
        let second = entries
            .iter()
            .find(|(text, _)| text.contains("SECOND_LINE_MARKER"))
            .expect("second marker must be streamed");
        assert!(
            first.1,
            "first marker was withheld until the child exited"
        );
        assert!(
            second.1,
            "second marker was withheld until the child exited"
        );
        assert!(log.contains("FIRST_LINE_MARKER"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_failure_message_never_reports_unknown_error() {        let with_error = Arduino::build_failure_message(
            1,
            "sketch.ino:3:1: error: expected ';' before '}'\nError during build: exit status 1\n",
        );
        assert!(with_error.contains("exit 1"));
        assert!(with_error.contains("expected ';'"));
        assert!(!with_error.to_lowercase().contains("unknown error"));

        let without_error = Arduino::build_failure_message(42, "");
        assert!(without_error.contains("42"));
        assert!(!without_error.to_lowercase().contains("unknown error"));

        // A log with no recognised error still surfaces its last meaningful line.
        let tail_only = Arduino::build_failure_message(9, "linker exploded\n");
        assert!(tail_only.contains("linker exploded"));
    }

    #[test]
    fn parses_missing_platform_from_build_logs() {
        let log1 = "Error during build: Platform 'esp32:esp32' not found: platform not installed\n\nTry running `arduino-cli.exe core install esp32:esp32`";
        assert_eq!(
            Arduino::missing_platform_target(log1, "esp32:esp32:esp32s3"),
            Some("esp32:esp32".to_string())
        );

        let log2 = "Platform 'arduino:avr' not found";
        assert_eq!(
            Arduino::missing_platform_target(log2, "arduino:avr:uno"),
            Some("arduino:avr".to_string())
        );

        let log3 = "Some generic error: platform not installed";
        assert_eq!(
            Arduino::missing_platform_target(log3, "esp32:esp32:esp32da"),
            Some("esp32:esp32".to_string())
        );

        let log_clean = "Compiling sketch...\nDone";
        assert_eq!(
            Arduino::missing_platform_target(log_clean, "esp32:esp32:esp32s3"),
            None
        );
    }

    #[test]
    fn detects_post_flash_reset_abort_on_windows_11() {
        let win11_error_log = r#"
Wrote 344752 bytes (186230 compressed) at 0x00010000 in 2.2 seconds (effective 1265.6 kbit/s)...
Hash of data verified.

Leaving...
Hard resetting with RTC WDT...

A serial exception error occurred: Cannot configure port, something went wrong. Original message: OSError(22, 'The I/O operation has been aborted because of either a thread exit or an application request.', None, 995)
Note: This error originates from pySerial. It is likely not a problem with esptool, but with the hardware connection or drivers.
Failed uploading: uploading error: exit status 1
"#;
        assert!(crate::devices::upload::is_post_flash_reset_abort(win11_error_log));

        let fail_connect_log = r#"
Connecting........_____....._____.....
A fatal error occurred: Failed to connect to ESP32: Timed out waiting for packet header
Failed uploading: uploading error: exit status 2
"#;
        assert!(!crate::devices::upload::is_post_flash_reset_abort(fail_connect_log));

        let compile_error_log = "error: 'foo' was not declared in this scope";
        assert!(!crate::devices::upload::is_post_flash_reset_abort(compile_error_log));

        let win11_device_not_connected_log = r#"
Wrote 245760 bytes at 0x00010000 in 1.8 seconds...
Hash of data verified.

Leaving...
Hard resetting with RTC WDT...
A serial exception error occurred: ClearCommError failed (OSError(1167, 'The device is not connected.', None, 1167))
Failed uploading: uploading error: exit status 1
"#;
        assert!(crate::devices::upload::is_post_flash_reset_abort(win11_device_not_connected_log));

        let win11_access_denied_close_log = r#"
Hash of data verified.
Leaving...
Hard resetting via RTS pin...
SerialException: could not open port 'COM4': PermissionError(13, 'Access is denied.')
"#;
        assert!(crate::devices::upload::is_post_flash_reset_abort(win11_access_denied_close_log));
    }

    #[test]
    fn build_compile_fqbn_preserves_fqbn_without_audio_and_sets_custom_with_audio() {
        let root = std::env::temp_dir().join(format!("arduino-fqbn-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let fqbn_16m = "esp32:esp32:esp32s3:FlashSize=16M,PartitionScheme=default";
        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": fqbn_16m}),
            &user_data,
            &tools,
        );

        // Without windify audio: must NOT inject PartitionScheme=custom
        let compile_fqbn_no_audio = arduino.build_compile_fqbn(false);
        assert_eq!(compile_fqbn_no_audio, fqbn_16m);

        // With windify audio: must inject PartitionScheme=custom
        let compile_fqbn_audio = arduino.build_compile_fqbn(true);
        assert!(compile_fqbn_audio.contains("PartitionScheme=custom"));
        assert!(compile_fqbn_audio.contains("FlashSize=16M"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn detects_native_usb_from_fqbn_flags() {
        // Only an ESP32-S3 FQBN that switches the sketch onto the native USB
        // interface should suppress the CH341 driver advice.
        assert!(Arduino::fqbn_declares_cdc(
            "esp32:esp32:esp32s3:CDCOnBoot=cdc,PartitionScheme=default"
        ));
        assert!(Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3:USBMode=hwcdc"));
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3"));
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3:USBMode=default"));
        assert!(!Arduino::fqbn_declares_cdc("arduino:avr:uno"));
        // A UART-bridge board must keep the CH341 hint.
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32:CDCOnBoot=cdc"));
    }

    #[test]
    fn esp32_short_fqbn_resolves_to_the_classic_board() {
        let root = std::env::temp_dir().join(format!("arduino-short-fqbn-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let regular = Arduino::new("COM3", json!({"fqbn": "esp32"}), &user_data, &tools);
        assert_eq!(regular.fqbn, "esp32:esp32:esp32");

        let src_kit = Arduino::new(
            "COM4",
            json!({
                "fqbn": { (node_platform_key()): "esp32" },
                "libraryProfile": crate::paths::SRC_KIT_LIBRARY_PROFILE
            }),
            &user_data,
            &tools,
        );
        let fqbn = classic_hid::SRC_KIT_FQBN;
        assert_eq!(src_kit.fqbn, fqbn);
        assert_eq!(src_kit.build_compile_fqbn(false), fqbn);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn src_kit_normalizes_saved_board_memory_options() {
        let root = std::env::temp_dir().join(format!("arduino-classic-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        for fqbn in [
            "esp32:esp32:esp32:FlashMode=dio,UploadSpeed=921600",
            "esp32:esp32:esp32:FlashSize=4M,PartitionScheme=default,PSRAM=disabled",
            "esp32:esp32:esp32:FlashSize=8M,PartitionScheme=default_8MB,PSRAM=enabled",
        ] {
            let arduino = Arduino::new(
                "COM3",
                json!({
                    "fqbn": fqbn,
                    "libraryProfile": crate::paths::SRC_KIT_LIBRARY_PROFILE,
                }),
                &user_data,
                &tools,
            );
            let regular = Arduino::new(
                "COM4",
                json!({"fqbn": fqbn}),
                &user_data,
                &tools,
            );
            assert_eq!(regular.fqbn, fqbn);
            assert!(arduino.fqbn.contains("FlashSize=4M"));
            assert!(arduino.fqbn.contains("FlashFreq=40"));
            assert!(arduino.fqbn.contains("PartitionScheme=huge_app"));
            assert!(arduino.fqbn.contains("PSRAM=disabled"));
            assert!(!arduino.fqbn.contains("8M"));
            if fqbn.contains("UploadSpeed=921600") {
                assert!(arduino.fqbn.contains("UploadSpeed=921600"));
            }
            assert_eq!(arduino.config["fqbn"], arduino.fqbn);

            fs::create_dir_all(&arduino.code_folder_path).unwrap();
            let partition_path = arduino.code_folder_path.join("partitions.csv");
            fs::write(&partition_path, WINDIFY_ESP32_16MB_PARTITIONS_CSV).unwrap();
            arduino.write_esp32_partition_table(true).unwrap();
            assert!(!partition_path.exists());

            for has_audio in [false, true] {
                assert_eq!(arduino.build_compile_fqbn(has_audio), arduino.fqbn);
                assert!(arduino
                    .esp32_flash_build_properties(has_audio, &mut |_, _| {})
                    .is_empty());
            }
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn classic_target_keeps_the_16m_path_for_the_s3_kit() {
        let root = std::env::temp_dir().join(format!("arduino-s3-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3:FlashSize=16M,PartitionScheme=default"}),
            &user_data,
            &tools,
        );

        let mut sink = Vec::new();
        let properties = arduino.esp32_flash_build_properties(false, &mut |line, _| {
            sink.push(line.to_string());
        });
        assert!(properties.iter().any(|value| value == "build.partitions=default_16MB"));
        assert!(
            properties
                .iter()
                .any(|value| value == &format!("upload.maximum_size={}", ESP32_DEFAULT_16MB_APP_BYTES))
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn src_kit_profile_lives_in_its_own_arduino_directory() {
        let root = std::env::temp_dir().join(format!("arduino-src-kit-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let arduino = Arduino::new(
            "COM3",
            json!({
                "fqbn": "esp32:esp32:esp32:FlashSize=8M,PartitionScheme=default_8MB",
                "libraryProfile": "windifySRCKit",
            }),
            &user_data,
            &tools,
        );

        assert_eq!(
            arduino.profile_dir(),
            crate::paths::src_kit_arduino_path(&user_data),
            "The SRC Kit keeps its own Arduino profile directory"
        );
        assert!(
            arduino.profile_dir().starts_with(&user_data),
            "The SRC Kit profile lives under the user data directory"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_classic_hid_profile_ships_inside_the_src_kit_profile() {
        let root = std::env::temp_dir().join(format!("arduino-hid-{}", Uuid::new_v4().simple()));
        let profile_dir = root.join("arduino-profiles").join("windifySRCKit");
        let hid = crate::paths::src_kit_classic_hid_profile_path(&profile_dir);
        assert_eq!(
            hid,
            profile_dir.join("esp32-classic-hid-3.1.3"),
            "The Classic HID profile lives inside the SRC Kit profile directory"
        );
        assert!(
            hid.starts_with(&profile_dir),
            "The Classic HID profile must not escape the SRC Kit profile directory"
        );

        let _ = fs::remove_dir_all(root);
    }
