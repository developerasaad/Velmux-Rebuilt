import SwiftUI

/// Inclusion and order are workspace intent. Rust resolves the stable source
/// identities and validates the resulting container and processing request.
struct VideoAudioTracksView: View {
    let source: InspectedSource
    let originals: [VideoAudioTrack]
    let onChange: ([VideoAudioTrack]?) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var ordered: [VideoAudioTrack]
    @State private var included: Set<String>

    init(source: InspectedSource, originals: [VideoAudioTrack], selected: [VideoAudioTrack]?,
         onChange: @escaping ([VideoAudioTrack]?) -> Void) {
        self.source = source; self.originals = originals; self.onChange = onChange
        let selected = selected ?? originals
        let selectedIds = Set(selected.map(Self.streamId))
        _ordered = State(initialValue: selected + originals.filter { !selectedIds.contains(Self.streamId($0)) })
        _included = State(initialValue: selectedIds)
    }

    private static func streamId(_ track: VideoAudioTrack) -> String {
        switch track.source {
        case .embedded(let streamId): return streamId
        }
    }

    private func details(_ track: VideoAudioTrack) -> (String, String) {
        guard let stream = source.info.streams.first(where: { $0.id == Self.streamId(track) }) else {
            return ("Unavailable source track", "Select the source again.")
        }
        let title = stream.metadata.first { $0.key.lowercased() == "title" }?.value
        let language = stream.metadata.first { $0.key.lowercased() == "language" }?.value
        let originalIndex = originals.firstIndex { Self.streamId($0) == stream.id }.map { $0 + 1 } ?? 1
        let name = title.flatMap { $0.isEmpty ? nil : String($0.prefix(128)) } ?? "Audio track \(originalIndex)"
        var facts = [stream.codec]
        if let language, !language.isEmpty { facts.append(String(language.prefix(64))) }
        if let rate = stream.audio?.sampleRate { facts.append("\(rate) Hz") }
        if let layout = stream.audio?.channelLayout { facts.append(String(layout.prefix(64))) }
        return (name, facts.joined(separator: " · "))
    }

    var body: some View {
        List(selection: $included) {
            Section {
                ForEach(ordered, id: \.trackId) { track in
                    let id = Self.streamId(track)
                    let text = details(track)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(text.0).lineLimit(2)
                        Text(text.1).font(.footnote).foregroundColor(.secondary).lineLimit(2)
                        if included.contains(id) {
                            let selected = ordered.filter { included.contains(Self.streamId($0)) }
                            let position = selected.firstIndex { $0.trackId == track.trackId } ?? 0
                            HStack {
                                Button("Move up") { move(track, by: -1) }
                                    .disabled(position == 0)
                                    .accessibilityLabel("Move \(text.0) up")
                                Button("Move down") { move(track, by: 1) }
                                    .disabled(position + 1 == selected.count)
                                    .accessibilityLabel("Move \(text.0) down")
                            }.buttonStyle(.borderless)
                        }
                    }
                    .tag(id)
                    .accessibilityIdentifier("audio-track-" + track.trackId)
                }
            } header: { Text("Output audio order") } footer: {
                Text("Select the output tracks and use Move up or Move down to set their order. Changes apply when you submit the conversion.")
            }
            Section {
                Button("Use all original audio tracks") {
                    ordered = originals
                    included = Set(originals.map(Self.streamId))
                    onChange(nil)
                }.accessibilityIdentifier("restore-original-audio-tracks")
                Text("\(included.count) audio tracks included").foregroundColor(.secondary)
                    .accessibilityIdentifier("included-audio-count")
            }
        }
        .listStyle(.insetGrouped)
        .environment(\.editMode, .constant(.active))
        .navigationTitle("Audio tracks")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        .onChange(of: included) { _ in commit() }
    }

    private func commit() {
        let selected = ordered.filter { included.contains(Self.streamId($0)) }
        onChange(selected == originals ? nil : selected)
    }

    private func move(_ track: VideoAudioTrack, by offset: Int) {
        let selectedIndices = ordered.indices.filter { included.contains(Self.streamId(ordered[$0])) }
        guard let position = selectedIndices.firstIndex(where: { ordered[$0].trackId == track.trackId }),
              selectedIndices.indices.contains(position + offset) else { return }
        ordered.swapAt(selectedIndices[position], selectedIndices[position + offset])
        commit()
    }
}
