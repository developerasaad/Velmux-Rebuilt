import XCTest

/// Exercises the actual system document picker. CI seeds generated fixtures in
/// the separate fixture application's Documents/UITestSources before this target
/// runs. Selecting its Files entry crosses the Velmux application's sandbox.
/// No application launch hook or direct picker-delegate invocation supplies URLs.
final class PickerFlowUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUpWithError() throws {
        continueAfterFailure = false
        app = XCUIApplication()
        app.launchArguments += ["-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        app.launch()
        try waitFor("The native Home screen did not become ready", timeout: 45) {
            self.app.buttons["tool-video-converter"].isHittable
        }
    }

    override func tearDownWithError() throws {
        if testRun?.hasSucceeded == false {
            capture("Failure — visible application and system picker")
            let hierarchy = XCTAttachment(string: app.debugDescription)
            hierarchy.name = "Failure accessibility hierarchy"
            hierarchy.lifetime = .keepAlways
            add(hierarchy)
        }
        app.terminate()
    }

    func testActualFilesPickerCancellationAndVideoConversion() throws {
        capture("Home before actual document selection")
        try tap(label: "Video Converter")
        let cancel = systemPickerCancel
        try waitFor("The system document picker did not present Cancel") { cancel.isHittable }
        capture("System video picker before cancellation")
        cancel.tap()
        try waitFor("Cancel did not return to Home") {
            self.app.buttons["tool-video-converter"].isHittable
                && self.app.buttons["tool-video-converter"].isEnabled
                && !self.systemPickerCancel.exists
                && !self.app.buttons["convert"].exists
        }
        XCTAssertFalse(element(label: "Source unavailable").exists, "System picker cancellation must not become a source error")
        XCTAssertFalse(element(label: "Source preparation failed").exists)
        capture("Home after actual picker cancellation")

        try tap(label: "Video Converter")
        // CI seeds the same generated MP4 bytes under a generic-data extension
        // in the external fixture app. The actual picker must not hide it based
        // on native media UTIs; successful conversion requires Rust inspection.
        try selectSeededDocument("video.bin")
        try waitForWorkspace(source: "video.bin")
        let compatibility = app.buttons["prepare-compatibility-preview"]
        try waitFor("The source preview did not offer an explicit compatibility request") { compatibility.isHittable }
        compatibility.tap()
        try waitFor("The requested decoded compatibility preview was not ready", timeout: 45) {
            self.app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Compatibility preview:")).firstMatch.exists
                && self.app.otherElements["media-preview"].exists
        }
        capture("Video workspace — explicitly requested compatibility preview")
        try choose(id: "output-format", option: "MP4")
        try choose(id: "video-codec", option: "H.264")
        let stem = "picker-video-" + UUID().uuidString.lowercased()
        try setOutputName(stem)
        try exerciseCompression()
        capture("Video workspace — actual selected source and H.264")
        try submitConversion()
        try waitForCompletedOutput(stem + ".mp4")
        capture("Jobs — actual picker video conversion completed")
        try verifySettingsPersistenceAndRestore()
    }

    func testActualFilesPickerAudioConversion() throws {
        try tap(label: "Audio Converter", scroll: true)
        try selectSeededDocument("stereo.wav")
        try waitForWorkspace(source: "stereo.wav")
        try prepareSourceWaveform()
        try choose(id: "output-format", option: "M4A")
        try choose(id: "audio-codec", option: "AAC-LC")
        let stem = "picker-audio-" + UUID().uuidString.lowercased()
        try setOutputName(stem)
        try exerciseCompression()
        try enableAudioNormalization()
        try exerciseTextMetadata("Velmux controlled audio title")
        capture("Audio workspace — actual selected source and AAC")
        try submitConversion()
        try waitForCompletedOutput(stem + ".m4a")
        capture("Jobs — actual picker audio conversion completed")
    }

    func testActualFilesAudioTrackEditorPreservesOrderAndWorkspaceDraft() throws {
        try tap(label: "Video Converter")
        try selectSeededDocument("audio-tracks.mkv")
        try waitForWorkspace(source: "audio-tracks.mkv")
        let stem = "track-editor-" + UUID().uuidString.lowercased()
        try setOutputName(stem)
        let tracks = app.buttons["video-audio-tracks"]
        for _ in 0..<6 { if fullyVisible(tracks) { break }; app.swipeUp() }
        try waitFor("The focused audio-track editor was not reachable") { self.fullyVisible(tracks) }
        tracks.tap()
        let english = app.staticTexts["Short English"].firstMatch
        let french = app.staticTexts["Long French"].firstMatch
        let count = app.staticTexts["included-audio-count"]
        try waitFor("Native track selection did not expose both inspected titles") {
            english.isHittable && french.isHittable && count.label == "2 audio tracks included"
        }
        let frenchUp = app.buttons["Move Long French up"]
        let englishUp = app.buttons["Move Short English up"]
        XCTAssertFalse(englishUp.isEnabled)
        XCTAssertTrue(frenchUp.isEnabled)
        frenchUp.tap()
        try waitFor("The native Move up action did not reorder the actual track rows") {
            french.frame.minY < english.frame.minY && !frenchUp.isEnabled && englishUp.isEnabled
        }
        capture("Audio tracks — French reordered before English")
        app.navigationBars.buttons["Done"].tap()
        try waitFor("Returning from tracks discarded the filename draft") {
            self.app.textFields["output-filename"].value as? String == stem
        }
        tracks.tap()
        try waitFor("Reopening the editor did not retain the explicit track order") {
            french.isHittable && english.isHittable && french.frame.minY < english.frame.minY
        }
        // Activate native selection rows, not the independent Move buttons.
        english.tap()
        try waitFor("Deselecting English did not change the intended track inventory") {
            count.label == "1 audio tracks included"
        }
        french.tap()
        try waitFor("Removing both embedded tracks did not preserve an explicit empty selection") {
            count.label == "0 audio tracks included"
        }
        app.navigationBars.buttons["Done"].tap()
        try waitFor("The converter did not reflect video-only output intent") {
            tracks.label.contains("0 included")
        }
        try choose(id: "output-format", option: "MP4")
        XCTAssertEqual(app.textFields["output-filename"].value as? String, stem)
        tracks.tap()
        let restore = app.buttons["restore-original-audio-tracks"]
        try waitFor("The native restore-original action was not available") { restore.isHittable }
        restore.tap()
        try waitFor("Restoring original tracks did not restore their selection and order") {
            count.label == "2 audio tracks included" && english.frame.minY < french.frame.minY
        }
        capture("Audio tracks — original inclusion and order restored")
        app.navigationBars.buttons["Done"].tap()
        try waitFor("Restoring tracks discarded an unrelated filename draft") {
            self.app.textFields["output-filename"].value as? String == stem
        }
    }

    private func selectSeededDocument(_ fileName: String) throws {
        try waitFor("The system document picker was not presented") {
            self.systemPickerCancel.isHittable
        }
        // A picker may reopen its previous directory. Navigate through its
        // visible Browse/Locations controls, never a synthetic URL/delegate call.
        var location: XCUIElement?
        for _ in 0..<6 {
            location = ["On My iPhone", "On My iPad"].map { element(label: $0) }
                .first(where: { $0.exists && $0.isHittable })
            if location != nil { break }
            let browse = app.tabBars.buttons["Browse"].firstMatch
            let back = app.navigationBars.buttons.matching(NSPredicate(format: "label == 'Browse' OR label == 'Locations'")).firstMatch
            if back.exists && back.isHittable { back.tap() }
            else if browse.exists && browse.isHittable { browse.tap() }
            else if element(label: "Browse").isHittable { element(label: "Browse").tap() }
            else if element(label: "Locations").isHittable { element(label: "Locations").tap() }
            else { break }
        }
        guard let local = location else {
            capture("System picker — local Files location unavailable")
            throw failure("The real system picker did not expose On My iPhone/iPad; seeded fixture selection is unverified")
        }
        local.tap()
        try tap(label: "Velmux Media Fixtures")
        try tap(label: "UITestSources")
        capture("System Files picker — generated fixture folder")
        // shouldShowFileExtensions is enabled, but accept Files' extensionless
        // accessibility label when that system presentation is used.
        let base = (fileName as NSString).deletingPathExtension
        try waitFor("The seeded fixture \(fileName) was not visible in the actual Files picker") {
            self.element(label: fileName).isHittable || self.element(label: base).isHittable
        }
        let file = app.cells.matching(NSPredicate(
            format: "label == %@ OR label BEGINSWITH %@ OR label == %@ OR label BEGINSWITH %@",
            fileName, fileName + ", ", base, base + ", "
        )).firstMatch
        try waitFor("The actual Files document cell was not reachable") { file.isHittable && file.isEnabled }
        // Activate the actual document Cell. Neither its decorative thumbnail
        // nor its filename child acknowledged selection in retained failures.
        file.tap()
        // iOS versions presenting an explicit Open action still use the real
        // picker action. Single-selection versions dismiss on the file tap.
        let open = app.navigationBars.buttons["Open"].firstMatch
        if open.waitForExistence(timeout: 1), open.isHittable { open.tap() }
        try waitFor("The selected Files document did not dismiss the native picker", timeout: 30) {
            !self.systemPickerCancel.exists
        }
    }

    private func waitForWorkspace(source: String) throws {
        try waitFor("The selected source did not open a converter workspace", timeout: 45) {
            self.app.descendants(matching: .any).matching(identifier: "source-name").firstMatch.exists
                && self.element(label: source).exists
        }
        XCTAssertFalse(app.buttons["Cancel"].exists, "The system picker must dismiss after selection")
        capture("Workspace — inspected \(source)")
    }

    private func choose(id: String, option: String) throws {
        let row = app.buttons[id]
        for _ in 0..<6 { if row.isHittable { break }; app.swipeUp() }
        try waitFor("The native choice row \(id) was not reachable") { row.isHittable }
        row.tap()
        try tap(label: option)
        try waitFor("The native choice sheet did not apply \(option)") { row.label.contains(option) }
    }

    private func setOutputName(_ stem: String) throws {
        let field = app.textFields["output-filename"]
        for _ in 0..<6 { if field.isHittable { break }; app.swipeUp() }
        try waitFor("The native filename field was not reachable") { field.isHittable }
        field.tap()
        let current = (field.value as? String) ?? ""
        guard !current.isEmpty, current.count <= 128 else { throw failure("The filename default was not exposed") }
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: current.count))
        field.typeText(stem)
        try waitFor("The native filename did not update") { (field.value as? String) == stem }
        let keyboard = app.keyboards
        let toolbarDone = app.toolbars.buttons["Done"].firstMatch
        if toolbarDone.exists && toolbarDone.isHittable { toolbarDone.tap() }
        else {
            for title in ["Done", "Return"] {
                let button = keyboard.buttons[title].firstMatch
                if button.exists && button.isHittable { button.tap(); break }
            }
        }
        try waitFor("Done did not dismiss the native filename keyboard") { !keyboard.firstMatch.exists }
    }

    private func exerciseCompression() throws {
        let reduce = app.switches["reduce-file-size"]
        for _ in 0..<6 { if reduce.isHittable { break }; app.swipeUp() }
        try waitFor("The native compression switch was not reachable") { reduce.isHittable }
        XCTAssertEqual(reduce.value as? String, "0", "Compression must start disabled")
        // SwiftUI exposes the entire labeled row as a Switch, with the actual
        // 51×31 native switch as its child. A row-center tap lands between the
        // text and thumb and does not activate this standard native control.
        let nativeSwitch = reduce.switches.firstMatch
        try waitFor("The native compression switch thumb was not reachable") { nativeSwitch.isHittable }
        nativeSwitch.tap()
        try waitFor("The compression switch did not acknowledge the edit") {
            reduce.value as? String == "1" && self.app.buttons["compression-mode"].exists
        }
        try choose(id: "compression-mode", option: "Target File Size")
        let target = app.textFields["compression-target"]
        for _ in 0..<6 { if target.isHittable { break }; app.swipeUp() }
        try waitFor("The native target input was not reachable") { target.isHittable }
        target.tap()
        target.typeText("0")
        try waitFor("The target input did not acknowledge the invalid value") { target.value as? String == "0" }
        let done = app.toolbars.buttons["Done"].firstMatch
        try waitFor("The target keyboard did not expose Done") { done.isHittable }
        done.tap()
        try waitFor("The target keyboard did not dismiss") { !self.app.keyboards.firstMatch.exists }
        let convert = app.buttons["convert"]
        for _ in 0..<6 { if convert.exists { break }; app.swipeUp() }
        try waitFor("An invalid visible target draft must prevent submission") { convert.exists && !convert.isEnabled }
        capture("Compression — invalid target draft blocks conversion")
        let mode = app.buttons["compression-mode"]
        for _ in 0..<6 { if mode.isHittable { break }; app.swipeDown() }
        try choose(id: "compression-mode", option: "Balanced Quality")
        for _ in 0..<6 { if convert.isHittable { break }; app.swipeUp() }
        try waitFor("A valid compression preset must restore submission") { convert.exists && convert.isEnabled }
        capture("Compression — UI-selected Balanced Quality")
    }

    private func prepareSourceWaveform() throws {
        let prepare = app.buttons["prepare-waveform"]
        for _ in 0..<6 {
            if fullyVisible(prepare) { break }
            app.swipeUp()
        }
        try waitFor("The native Show waveform action was not reachable") { self.fullyVisible(prepare) && prepare.isEnabled }
        XCTAssertEqual(prepare.label, "Show waveform", "Whole-source decoding must be explicitly requested")
        prepare.tap()
        let waveform = app.descendants(matching: .any).matching(identifier: "source-waveform").firstMatch
        try waitFor("The requested decoded source waveform did not appear", timeout: 45) {
            waveform.exists && (waveform.value as? String) == "2.00 seconds. Peak and RMS across all audio channels."
        }
        XCTAssertEqual(waveform.label, "Decoded source waveform")
        XCTAssertTrue(app.navigationBars["Audio Converter"].exists, "Source analysis must remain in its workspace")
        XCTAssertFalse(app.navigationBars["Jobs"].exists)
        capture("Audio workspace — explicitly requested decoded source waveform")
    }

    private func exerciseTextMetadata(_ title: String) throws {
        let disclosure = app.buttons.matching(NSPredicate(format: "label == %@", "Metadata")).firstMatch
        for _ in 0..<8 {
            if fullyVisible(disclosure) { break }
            app.swipeUp()
        }
        try waitFor("The native Metadata disclosure was not reachable") { self.fullyVisible(disclosure) }
        disclosure.tap()
        try chooseMetadataTitleMode("Set", scrollUp: true)
        let field = app.textFields["metadata-title-value"]
        for _ in 0..<4 { if fullyVisible(field) { break }; app.swipeUp() }
        try waitFor("Setting embedded title did not expose its native text input") { self.fullyVisible(field) }
        field.tap()
        let current = (field.value as? String) ?? ""
        if !current.isEmpty && current != field.placeholderValue {
            field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: current.count))
        }
        field.typeText(title)
        try waitFor("The embedded title input did not acknowledge the text") { field.value as? String == title }
        let done = app.toolbars.buttons["Done"].firstMatch
        try waitFor("The metadata keyboard did not expose Done") { done.isHittable }
        done.tap()
        try waitFor("Done did not dismiss the metadata keyboard") { !self.app.keyboards.firstMatch.exists }

        try chooseMetadataTitleMode("Remove")
        try waitFor("Remove must hide the inactive title text input") { !field.exists }
        try chooseMetadataTitleMode("Keep original")
        try waitFor("Keep original must leave no active title text input") { !field.exists }
        try chooseMetadataTitleMode("Set")
        try waitFor("Returning to Set discarded the title draft") { field.value as? String == title }

        let codec = app.buttons["audio-codec"]
        for _ in 0..<8 { if fullyVisible(codec) { break }; app.swipeDown() }
        try choose(id: "audio-codec", option: "AAC-LC")
        for _ in 0..<8 { if fullyVisible(field) { break }; app.swipeUp() }
        try waitFor("Refreshing output choices discarded the explicit metadata edit") {
            self.fullyVisible(field) && field.value as? String == title
        }

        app.buttons["jobs-action"].tap()
        try waitFor("The workspace Jobs action did not open Jobs") { self.app.navigationBars["Jobs"].exists }
        let back = app.navigationBars.buttons.element(boundBy: 0)
        try waitFor("Jobs did not expose native Back") { back.isHittable }
        back.tap()
        try waitFor("Returning from Jobs did not restore the converter") { self.app.navigationBars["Audio Converter"].exists }
        for _ in 0..<8 { if fullyVisible(field) { break }; app.swipeUp() }
        try waitFor("Returning from Jobs discarded the embedded title draft") {
            self.fullyVisible(field) && field.value as? String == title
        }
        capture("Metadata — explicit title retained through modes, choices and Jobs")
    }

    private func chooseMetadataTitleMode(_ mode: String, scrollUp: Bool = false) throws {
        let actions = app.buttons.matching(identifier: "metadata-title-mode")
        let action = actions.firstMatch
        for _ in 0..<4 {
            if fullyVisible(action) { break }
            if scrollUp { app.swipeUp() } else { app.swipeDown() }
        }
        try waitFor("The native embedded-title action was not uniquely reachable") {
            actions.count == 1 && self.fullyVisible(action) && action.isEnabled
        }
        action.tap()
        let option = app.buttons[mode].firstMatch
        try waitFor("The native metadata menu did not expose \(mode)") { option.isHittable && option.isEnabled }
        option.tap()
    }

    private func enableAudioNormalization() throws {
        // Compression finishes near the bottom of the Form. Reveal the actual
        // earlier disclosure row before opening its native adjustment controls.
        let adjustments = app.buttons.matching(NSPredicate(format: "label == %@", "Audio adjustments")).firstMatch
        for _ in 0..<6 {
            if fullyVisible(adjustments) { break }
            app.swipeDown()
        }
        try waitFor("The native Audio adjustments disclosure was not reachable") {
            self.fullyVisible(adjustments) && adjustments.isEnabled
        }
        adjustments.tap()
        let normalization = app.switches["audio-normalize-loudness"]
        for _ in 0..<6 {
            if fullyVisible(normalization) { break }
            app.swipeUp()
        }
        try waitFor("Audio adjustments did not reveal the complete normalization switch") {
            self.fullyVisible(normalization) && normalization.isEnabled
        }
        XCTAssertEqual(normalization.value as? String, "0", "Normalization must start disabled")
        // Activate the actual native switch, rather than the center of the
        // enclosing SwiftUI label row, as in the compression interaction above.
        let nativeSwitch = normalization.switches.firstMatch
        try waitFor("The native normalization switch thumb was not reachable") {
            self.fullyVisible(nativeSwitch) && nativeSwitch.isEnabled
        }
        nativeSwitch.tap()
        try waitFor("The normalization switch did not acknowledge the edit") {
            normalization.value as? String == "1"
        }
        try exerciseAudioReverseSwitch()
        XCTAssertEqual(normalization.value as? String, "1", "Changing reversal must preserve the existing normalization draft")
        capture("Audio adjustments — native normalization enabled")
    }

    private func exerciseAudioReverseSwitch() throws {
        let reversal = app.switches["audio-reverse"]
        for _ in 0..<6 {
            if fullyVisible(reversal) { break }
            app.swipeDown()
        }
        try waitFor("The Rust-applicable Reverse control was not reachable") {
            self.fullyVisible(reversal) && reversal.isEnabled
        }
        XCTAssertEqual(reversal.value as? String, "0", "Reversal must start disabled")
        for enabled in [true, false] {
            let nativeSwitch = reversal.switches.firstMatch
            try waitFor("The actual native Reverse switch thumb was not reachable") {
                self.fullyVisible(nativeSwitch) && nativeSwitch.isEnabled
            }
            nativeSwitch.tap()
            try waitFor("Reverse did not acknowledge its visible adjustment draft") {
                reversal.value as? String == (enabled ? "1" : "0")
            }
        }
        // This existing normalized AAC case remains forward playback. A separate
        // native integration case verifies an accepted reverse=true FLAC output
        // against every independently decoded source sample tuple.
    }

    private func fullyVisible(_ control: XCUIElement) -> Bool {
        guard control.exists, control.isHittable else { return false }
        return app.frame.insetBy(dx: 0, dy: 44).contains(control.frame)
    }

    private func submitConversion() throws {
        let convert = app.buttons["convert"]
        // isHittable can become true while only the top of a Form row is
        // visible. Keep the entire button above the home gesture region so its
        // native center tap reaches the action rather than the screen edge.
        for _ in 0..<6 {
            if fullyVisible(convert) { break }
            app.swipeUp()
        }
        try waitFor("The complete native Convert button was not reachable") { self.fullyVisible(convert) && convert.isEnabled }
        capture("Convert — fully visible native submission action")
        convert.tap()
        try waitFor("The native Convert action did not open Jobs") {
            self.app.navigationBars["Jobs"].exists
        }
    }

    private func waitForCompletedOutput(_ name: String) throws {
        // SwiftUI List exposes the Section's status and actions in separate
        // native cells. Use each actual control's identity instead of treating
        // the first inherited Section identifier as an encompassing container.
        let status = app.staticTexts["job-status-" + name]
        try waitFor("The accepted native job did not publish \(name)", timeout: 90) {
            status.exists && status.label == "Completed"
        }
        XCTAssertTrue(app.staticTexts[name].exists, "The completed result must display this exact request's filename")
        for (identifier, title) in [("job-open-", "Open"), ("job-share-", "Share")] {
            let action = app.buttons[identifier + name]
            for _ in 0..<6 {
                if action.exists && action.isHittable { break }
                app.swipeUp()
            }
            XCTAssertTrue(action.exists && action.isEnabled && action.isHittable,
                          "This completed result must have its own reachable \(title) action")
            XCTAssertEqual(action.label, title)
        }
        XCTAssertNotEqual(status.label, "Failed")
    }

    private var systemPickerCancel: XCUIElement {
        // Home also exposes Cancel while preparing a selection. The real Files
        // picker owns the navigation-bar action; never tap an obscured Home row.
        app.navigationBars.buttons.matching(NSPredicate(format: "label == %@", "Cancel")).firstMatch
    }

    private func verifySettingsPersistenceAndRestore() throws {
        for _ in 0..<3 {
            if app.buttons["tool-video-converter"].isHittable { break }
            let back = app.navigationBars.buttons.element(boundBy: 0)
            try waitFor("Native navigation did not expose Back") { back.isHittable }
            back.tap()
        }
        try waitFor("Native navigation did not return Home") { self.app.buttons["tool-video-converter"].isHittable }
        app.buttons["settings-action"].tap()
        try waitFor("Settings did not expose appearance controls") { self.element(label: "Appearance").exists }
        XCTAssertTrue(element(label: "Files app → Velmux → Velmux").exists, "Settings must show the user-accessible Files location")
        let choices = ["System", "Light", "Dark"]
        guard let original = choices.first(where: { appearanceSelected($0) }) else {
            throw failure("Settings did not expose its selected appearance")
        }
        capture("Settings — original appearance and output location")
        let changed = original == "Dark" ? "Light" : "Dark"
        defer {
            // Restore the actual prior preference even when a persistence
            // assertion fails. A cleanup failure remains a test failure.
            do {
                if !element(label: "Appearance").exists {
                    app.terminate()
                    app.launch()
                    try waitForHome()
                    app.buttons["settings-action"].tap()
                }
                try tap(label: original)
                try waitFor("The original appearance preference was not restored") { self.appearanceSelected(original) }
            } catch {
                XCTFail("Unable to restore the original appearance: \(error)")
            }
        }
        try tap(label: changed)
        try waitFor("The selected appearance was not applied") { self.appearanceSelected(changed) }
        capture("Settings — \(changed.lowercased()) appearance applied")
        app.terminate()
        app.launch()
        try waitForHome()
        app.buttons["settings-action"].tap()
        try waitFor("Appearance did not persist across application relaunch") { self.appearanceSelected(changed) }
        capture("Settings — \(changed.lowercased()) appearance persisted after relaunch")
    }

    private func appearanceSelected(_ label: String) -> Bool {
        let option = app.buttons.matching(NSPredicate(format: "label == %@", label)).firstMatch
        guard option.exists else { return false }
        return option.isSelected || (option.value as? String) == "1" || (option.value as? NSNumber)?.boolValue == true
    }

    private func waitForHome() throws {
        try waitFor("The native Home screen did not become ready after relaunch", timeout: 45) {
            self.app.buttons["tool-video-converter"].isHittable
        }
    }

    private func element(label: String) -> XCUIElement {
        // Files can append traits after the visible name. Native controls can
        // combine their current value with their title in one accessible label.
        let query = app.descendants(matching: .any).matching(NSPredicate(
            format: "label == %@ OR label BEGINSWITH %@ OR label BEGINSWITH %@",
            label, label + "\n", label + ", "
        ))
        return query.allElementsBoundByIndex.first(where: { $0.isHittable }) ?? query.firstMatch
    }

    private func tap(label: String, scroll: Bool = false) throws {
        if scroll {
            for _ in 0..<6 {
                if element(label: label).isHittable { break }
                app.swipeUp()
            }
        }
        try waitFor("The visible control '\(label)' was not reachable") { self.element(label: label).isHittable }
        element(label: label).tap()
    }

    private func waitFor(_ description: String, timeout: TimeInterval = 20, condition: @escaping () -> Bool) throws {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        guard XCTWaiter.wait(for: [expectation], timeout: timeout) == .completed else {
            capture(description)
            throw failure(description)
        }
    }

    private func capture(_ name: String) {
        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private func failure(_ description: String) -> NSError {
        NSError(domain: "Velmux.PickerUITests", code: 1, userInfo: [NSLocalizedDescriptionKey: description])
    }
}
