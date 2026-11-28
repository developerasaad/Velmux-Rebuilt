import SwiftUI

/// A source overview from Rust-decoded samples, separate from output settings.
/// Playback and scrubbing remain with the existing native media player.
struct AudioWaveformView: View {
    let session: AppSession
    let source: InspectedSource
    @State private var waveform: AudioWaveform?
    @State private var requested = false
    @State private var generation = 0
    @State private var loading = false
    @State private var failure: String?

    private var streamId: String? {
        let audio = source.info.streams.filter { $0.kind == .audio }
        return audio.count == 1 ? audio[0].id : nil
    }

    var body: some View {
        if let streamId {
            VStack(alignment: .leading, spacing: 6) {
                Text("Source waveform").font(.caption).foregroundColor(.secondary)
                if let waveform {
                    let seconds = String(format: "%.2f", Double(waveform.durationUs) / 1_000_000)
                    Canvas { context, size in
                        let total = Double(waveform.durationUs)
                        var center = Path()
                        center.move(to: CGPoint(x: 0, y: size.height / 2))
                        center.addLine(to: CGPoint(x: size.width, y: size.height / 2))
                        context.stroke(center, with: .color(.secondary.opacity(0.4)), lineWidth: 1)
                        if total > 0 {
                            for bin in waveform.bins {
                                let left = CGFloat(Double(bin.startUs) / total) * size.width
                                let width = max(0.5, CGFloat(Double(bin.durationUs) / total) * size.width)
                                let peak = CGFloat(min(1, max(0, bin.peakAmplitude))) * size.height / 2
                                let rms = CGFloat(min(1, max(0, bin.rmsAmplitude))) * size.height / 2
                                context.fill(Path(CGRect(x: left, y: size.height / 2 - peak,
                                                         width: width, height: 2 * peak)), with: .color(.secondary.opacity(0.55)))
                                context.fill(Path(CGRect(x: left, y: size.height / 2 - rms,
                                                         width: width, height: 2 * rms)), with: .color(.accentColor))
                            }
                        }
                    }
                    .frame(height: 72)
                    .accessibilityLabel("Decoded source waveform")
                    .accessibilityValue("\(seconds) seconds. Peak and RMS across all audio channels.")
                    .accessibilityIdentifier("source-waveform")
                    Text("\(seconds) s · Peak and RMS across all channels").font(.footnote).foregroundColor(.secondary)
                    if waveform.bins.contains(where: { $0.peakAmplitude > 1 }) {
                        Text("Some source samples exceed 0 dBFS. Waveform height is capped for display.")
                            .font(.footnote).foregroundColor(.secondary)
                    }
                }
                if loading {
                    HStack {
                        ProgressView()
                        Button("Cancel waveform") { requested = false; generation += 1 }
                    }
                } else if waveform == nil || failure != nil {
                    Button(failure == nil ? "Show waveform" : "Retry waveform") {
                        requested = true; generation += 1
                    }.accessibilityIdentifier("prepare-waveform")
                }
                if let failure { Text(failure).font(.footnote).foregroundColor(.red) }
            }
            .task(id: generation) {
                // Form may retire and recreate an offscreen cell. A completed
                // source overview is reused across visibility/configuration edits.
                guard requested, waveform == nil else { loading = false; return }
                let current = generation
                loading = true; failure = nil
                defer { if current == generation { loading = false } }
                do {
                    let value = try await session.prepareWaveform(sourceId: source.id, streamId: streamId)
                    guard !Task.isCancelled, current == generation else { return }
                    waveform = value
                } catch {
                    if !Task.isCancelled, current == generation { failure = session.errorDetail(error) }
                }
            }
        }
    }
}
