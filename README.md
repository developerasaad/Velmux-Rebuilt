# Velmux

An offline Android and iOS media utility under active development. Milestones 1 and 2 are verified. Basic Video/Audio Converter workflows, real previews, persistent SQLite jobs and verified native publication work end to end; see PROGRESS.md for inspected CI evidence and physical-device/hardware-testing limitations. Milestone 3 is explicitly authorized and in progress; Milestone 4 is not authorized.

Rust owns the engine and operational policy. The authorized Milestone 3 migration uses independent Kotlin/Jetpack Compose/Material 3 Android and Swift/SwiftUI iOS interfaces with direct generated UniFFI Kotlin/Swift bindings. Native providers retain operating-system facilities. Historical M1/M2 evidence predates this migration. Final native Android and direct SwiftUI layout/build/runtime gates passed at 6a6f8fe. Subsequent converter changes require their affected runtime checks. See REQUIREMENTS.md for the complete product scope, IMPLEMENTATION.md for decisions, and PROGRESS.md for actual verification evidence.

Local incremental compilation and controlled physical Android testing are the default. GitHub Actions supplies exact native-cache exports, unavailable simulator/OS runtime coverage and necessary independent verification. Generated files, native archives and downloaded tools remain ignored. No application releases are published.

## Local development

Use Rust1.99.1 with rustfmt/clippy and the required cross targets, JDK21, Android SDK35/build-tools35.0.0, NDK27.2.12479018, Python3.9+ and pkg-config. Apple compilation requires Xcode on macOS; CI uses Xcode16.4, while unsigned arm64/iOS15 device-target compilation is verified locally with Xcode16.2/SDK18.2. The current Intel workstation has no simulator runtime, so arm64 simulator runtime verification stays on targeted macOS CI. Device-target builds are unsigned and do not prove iOS physical runtime.

Run canonical commands from the repository root:

```sh
bash scripts/build.sh android        # local Debug, arm64-v8a only by default
bash scripts/test.sh android         # controlled physical-device smoke test
VELMUX_ANDROID_ABIS="arm64-v8a x86_64" bash scripts/build.sh android
bash scripts/build.sh ios-device
bash scripts/build.sh ios-simulator  # arm64 cross compilation; not Intel runtime
bash scripts/test.sh ios-simulator   # requires a supported arm64 simulator/runtime
bash scripts/build.sh host
bash scripts/test.sh host
```

`VELMUX_BUILD_CONFIGURATION=Release` requests release compilation; local builds default to Debug and CI defaults to Release. `VELMUX_ANDROID_ABIS` selects supported APK ABIs; `ANDROID_SERIAL` selects one authorized device when several are attached. `scripts/lib/development.sh` supplies process-local SDK/NDK/JDK paths and a repository-local Gradle cache. It can find an optional JDK21 under ignored `.reference/local-tools/`; otherwise set JAVA_HOME to an installed JDK21. It does not edit shell profiles or global defaults. Keep compiler override variables CC/CXX/CFLAGS/CXXFLAGS/CPPFLAGS/LDFLAGS unset. Native tool changes belong in verified construction recipes.

Builds first validate the local compiled prefix, then use a recorded compatible archive. `python3 scripts/ffmpeg/restore.py android arm64-v8a` and the analogous `ios device-arm64`, `ios sim-arm64` or `android x86_64` commands download pinned, authenticated Actions artifacts and install them after archive, recipe, ABI, feature and integrity checks. Set VELMUX_NATIVE_ARCHIVE_DIR to consume an already downloaded archive instead. Original BUILD-IDENTITY is preserved; relocatable package metadata retains its original bytes and is checked after rewriting installation paths.

When a downloadable archive expires, dispatch `Export existing native cache` with android-arm64, android-x86_64 or ios-arm64. It restores exact preserved cache keys, fails on a cache miss and exports only compiled archives, headers, package metadata, capability data and provenance/checksums. It never compiles FFmpeg. Update the inspected archive registry after retrieving the new result. No unsupported cache-service credentials are used.

Missing or incompatible native artifacts fail clearly. Deliberate construction is separate: `VELMUX_FFMPEG_JOBS=2 bash scripts/ffmpeg/resolve.sh host --build` or `bash scripts/ffmpeg/resolve.sh android --build arm64-v8a`. It requires CMake/Ninja/Meson/pkg-config and the existing maintained source recipes; fresh host construction also needs Autoconf/Automake and the pinned libtool macro path. Repository-local Automake under `.reference/local-tools/automake-*/bin` is discovered without changing global tools. A Linux host cache cannot supply macOS libraries. Construction is resumable and must pass actual capability validation before consumption. Canonical local host build/test, independent media verification and strict Clippy now pass on the Intel/macOS14.8.9 workstation; see PROGRESS.md for the tested source and evidence. Ordinary application edits do not alter dependency recipes or invalidate these archives.

Physical Android verification uses replacement installation without data clearing; signing/version conflicts stop rather than uninstall. The nine default controlled cases cover native selection, actual conversion/publication, native playback/seeking, codec declarations, waveform samples, exact audio reversal and H.264/Float32 AVI copying while preserving originals and unrelated Jobs. APKs are built before the runner waits up to180s for an unlocked phone; it wakes the display without bypassing credentials or changing system settings. Seven resulting publications are independently inspected and decoded, including exact sample tuples and rational video timing. Additional inspected safe cases can be selected with VELMUX_ANDROID_TESTS (AndroidJUnitRunner class selector). Do not run emulator-only settings/font or destructive scenarios on a personal phone. No adb root, device wipe, unrestricted logcat or personal media collection is used in the physical runner. Local evidence stays under ignored build/physical-android and must be reviewed before any sharing. Independent fixture/output tools are development-only, never the production engine.

The final physical source roots are `core/`, `android/` and `ios/`, with lowercase native `src/ui/` directories. The obsolete shared UI and Kotlin Apple bridge have been retired after the functional native replacement passed its runtime/media gate. Final source and build-path regressions passed at 6a6f8fe; later M3 changes remain subject to renewed verification. Each native application session owns one Rust engine for the process; screens do not own shutdown. Preserve in-progress Rust work and user media through this transition. See IMPLEMENTATION.md for sequencing and PROGRESS.md for actual state.

Velmux has proprietary commercialization intent. The development repository remains public for now for GitHub Actions allowances; this is not an open-source product or an application distribution channel. No project license, commercial licensing arrangement, release or store preparation is authorized.

Build products remain under ignored `build/`, module `build/`, `core/target/` and the FFmpeg builder's generated directories. Upstream dependency sources/checksums and reuse provenance are recorded in `scripts/ffmpeg-builder/versions.json` and `third_party/ffmpeg-provenance.md`. GPL components are enabled; nonfree components are excluded. Third-party licensing information remains unchanged; commercial distribution compatibility decisions are deferred to the owner.
