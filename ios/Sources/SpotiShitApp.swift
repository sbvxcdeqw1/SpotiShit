import AVFoundation
import AVKit
import SwiftUI
import UniformTypeIdentifiers

@main
struct SpotiShitApp: App {
    @StateObject private var model = PlayerModel.shared

    var body: some Scene {
        WindowGroup {
            LibraryView(model: model)
                .preferredColorScheme(.dark)
                .tint(Color(red: 0.77, green: 0.59, blue: 1))
        }
    }
}

private struct LibraryView: View {
    enum ImportMode { case audio, canvas(UUID) }

    @ObservedObject var model: PlayerModel
    @Environment(\.scenePhase) private var phase
    @State private var importing = false
    @State private var mode = ImportMode.audio
    @State private var showingPlayer = false
    @State private var showingSpotify = false

    var body: some View {
        NavigationStack {
            Group {
                if model.tracks.isEmpty {
                    ContentUnavailableView {
                        Label("Треки", systemImage: "music.note")
                    } description: {
                        Text("Добавь аудиофайлы, чтобы слушать их на iPhone и в CarPlay.")
                    } actions: {
                        Button("Добавить музыку", systemImage: "plus") {
                            openImport(.audio)
                        }
                        .buttonStyle(.borderedProminent)
                    }
                } else {
                    List(model.tracks) { track in
                        Button {
                            model.play(track.id)
                        } label: {
                            HStack(spacing: 12) {
                                Image(systemName: model.current?.id == track.id ? "waveform" : "music.note")
                                    .frame(width: 24)
                                    .foregroundStyle(.tint)
                                VStack(alignment: .leading, spacing: 4) {
                                    Text(track.title).foregroundStyle(.primary)
                                    if !track.artist.isEmpty {
                                        Text(track.artist).font(.subheadline).foregroundStyle(.secondary)
                                    }
                                }
                                Spacer()
                                if track.canvas != nil {
                                    Image(systemName: "film").foregroundStyle(.secondary)
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .contextMenu {
                            Button("Выбрать Canvas", systemImage: "film") {
                                openImport(.canvas(track.id))
                            }
                        }
                    }
                    .listStyle(.plain)
                }
            }
            .background(Color(red: 0.08, green: 0.06, blue: 0.11))
            .navigationTitle("Медиатека")
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Добавить музыку", systemImage: "plus") { openImport(.audio) }
                }
                ToolbarItem(placement: .topBarLeading) {
                    Button("Spotify", systemImage: "link") { showingSpotify = true }
                }
            }
            .sheet(isPresented: $showingSpotify) { SpotifyView(model: model) }
            .safeAreaInset(edge: .bottom) {
                if let current = model.current {
                    HStack {
                        Button {
                            showingPlayer = true
                        } label: {
                            VStack(alignment: .leading, spacing: 3) {
                                Text(current.title).fontWeight(.semibold).lineLimit(1)
                                Text(current.artist).font(.caption).foregroundStyle(.secondary)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .buttonStyle(.plain)
                        Button {
                            model.playing ? model.pause() : model.resume()
                        } label: {
                            Image(systemName: model.playing ? "pause.fill" : "play.fill")
                                .frame(width: 44, height: 44)
                        }
                        .accessibilityLabel(model.playing ? "Пауза" : "Воспроизвести")
                        Button {
                            model.next()
                        } label: {
                            Image(systemName: "forward.end.fill")
                                .frame(width: 44, height: 44)
                        }
                        .accessibilityLabel("Следующий трек")
                    }
                    .padding(.leading, 16)
                    .padding(.trailing, 8)
                    .background(.regularMaterial)
                }
            }
            .sheet(isPresented: $showingPlayer) {
                if let track = model.current {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 18) {
                            if let url = model.canvasURL(for: track), phase == .active {
                                CanvasView(url: url, playing: model.playing)
                                    .id(url)
                                    .aspectRatio(9.0 / 16.0, contentMode: .fit)
                                    .frame(maxHeight: 420)
                                    .frame(maxWidth: .infinity)
                            } else if let cover = model.cover {
                                Image(uiImage: cover).resizable().scaledToFit()
                                    .frame(maxWidth: .infinity, maxHeight: 360)
                                    .clipShape(RoundedRectangle(cornerRadius: 16))
                            }
                            Text(track.title).font(.largeTitle.bold())
                            Text(track.artist).foregroundStyle(.secondary)
                            PlaybackPosition(model: model)
                            HStack(spacing: 28) {
                                Button("Предыдущий", systemImage: "backward.end.fill") { model.previous() }
                                Button(model.playing ? "Пауза" : "Воспроизвести",
                                       systemImage: model.playing ? "pause.fill" : "play.fill") {
                                    model.playing ? model.pause() : model.resume()
                                }
                                Button("Следующий", systemImage: "forward.end.fill") { model.next() }
                            }
                            .labelStyle(.iconOnly)
                            .font(.title2)
                            .frame(maxWidth: .infinity)
                            Button("Выбрать Canvas", systemImage: "film") {
                                showingPlayer = false
                                openImport(.canvas(track.id))
                            }
                            .padding(.vertical, 8)
                        }
                        .padding(24)
                    }
                    .presentationDragIndicator(.visible)
                }
            }
            .fileImporter(isPresented: $importing, allowedContentTypes: allowedTypes,
                          allowsMultipleSelection: allowsMultiple) { result in
                let selection = mode
                Task {
                    do {
                        let urls = try result.get()
                        switch selection {
                        case .audio: try await model.importAudio(urls)
                        case .canvas(let id):
                            if let url = urls.first { try await model.importCanvas(url, for: id) }
                        }
                    } catch { model.error = error.localizedDescription }
                }
            }
            .alert("Не удалось выполнить действие", isPresented: Binding(
                get: { model.error != nil }, set: { if !$0 { model.error = nil } }
            )) {
                Button("Закрыть", role: .cancel) { model.error = nil }
            } message: {
                Text(model.error ?? "")
            }
        }
    }

    private var allowsMultiple: Bool {
        if case .audio = mode { return true }
        return false
    }

    private var allowedTypes: [UTType] { allowsMultiple ? [.audio] : [.movie] }

    private func openImport(_ selection: ImportMode) {
        mode = selection
        importing = true
    }
}

private struct SpotifyView: View {
    @ObservedObject var model: PlayerModel
    @ObservedObject private var spotify = SpotifyAccess.shared
    @Environment(\.dismiss) private var dismiss
    @AppStorage("spotifyClientID") private var clientID = ""
    @State private var link = ""
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                if spotify.connected {
                    Section("Добавить трек") {
                        TextField("Ссылка на трек Spotify", text: $link)
                            .keyboardType(.URL)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Button("Добавить и включить") {
                            perform {
                                try await model.addSpotifyTrack(from: link)
                                dismiss()
                            }
                        }
                        .disabled(link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                    Button("Выйти из Spotify", role: .destructive) {
                        model.disconnectSpotify()
                    }
                } else {
                    Section {
                        TextField("Client ID", text: $clientID)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Link("Spotify Developer Dashboard", destination: URL(string: "https://developer.spotify.com/dashboard")!)
                        Text("Укажи этот Redirect URI в настройках приложения Spotify")
                        Text(SpotifyAccess.redirect).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        Button("Войти через Spotify") { perform { try await spotify.signIn(clientID: clientID) } }
                    }
                }
                if busy { ProgressView() }
                if let error { Text(error).foregroundStyle(.red) }
            }
            .disabled(busy)
            .navigationTitle("Spotify")
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Готово") { dismiss() } } }
        }
    }

    private func perform(_ action: @escaping @MainActor () async throws -> Void) {
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do { try await action() }
            catch { self.error = error.localizedDescription }
        }
    }
}

private struct PlaybackPosition: View {
    @ObservedObject var model: PlayerModel
    @State private var preview: Double?

    var body: some View {
        Slider(value: Binding(
            get: { min(preview ?? model.position, max(1, model.duration)) },
            set: { preview = $0 }
        ), in: 0...max(1, model.duration)) { editing in
            if !editing, let preview {
                model.seek(preview)
                self.preview = nil
            }
        }
        .disabled(model.duration <= 0)
        .accessibilityLabel("Позиция воспроизведения")
        .onChange(of: model.current?.id) { _, _ in preview = nil }
    }
}

private struct CanvasView: UIViewRepresentable {
    let url: URL
    let playing: Bool

    func makeUIView(context: Context) -> CanvasSurface { CanvasSurface(url: url) }

    func updateUIView(_ view: CanvasSurface, context: Context) {
        playing ? view.player.play() : view.player.pause()
    }

    static func dismantleUIView(_ view: CanvasSurface, coordinator: ()) {
        view.player.pause()
    }
}

private final class CanvasSurface: UIView {
    override class var layerClass: AnyClass { AVPlayerLayer.self }

    let player = AVQueuePlayer()
    private var looper: AVPlayerLooper?

    init(url: URL) {
        super.init(frame: .zero)
        player.isMuted = true
        player.allowsExternalPlayback = false
        looper = AVPlayerLooper(player: player, templateItem: AVPlayerItem(url: url))
        let surface = layer as! AVPlayerLayer
        surface.player = player
        surface.videoGravity = .resizeAspectFill
        surface.cornerRadius = 16
        surface.masksToBounds = true
    }

    required init?(coder: NSCoder) { nil }
}
