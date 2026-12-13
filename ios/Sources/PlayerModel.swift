import AVFoundation
import Combine
import Foundation
import MediaPlayer
import UIKit

struct Track: Identifiable, Codable, Equatable {
    let id: UUID
    let title: String
    let artist: String
    let audio: String
    var canvas: String?
    var spotifyID: String? = nil
    var spotifyArtwork: URL? = nil
}

@MainActor
final class PlayerModel: ObservableObject {
    static let shared = PlayerModel()

    @Published private(set) var tracks: [Track] = []
    @Published private(set) var current: Track?
    @Published private(set) var playing = false
    @Published private(set) var position = 0.0
    @Published private(set) var duration = 0.0
    @Published private(set) var cover: UIImage?
    @Published private var downloadedCanvas: URL?
    @Published var error: String?

    private let player = AVQueuePlayer()
    private let documents = URL.documentsDirectory
    private var ids: [ObjectIdentifier: UUID] = [:]
    private var currentObserver: NSKeyValueObservation?
    private var rateObserver: NSKeyValueObservation?
    private var failureObserver: NSObjectProtocol?
    private var timeObserver: Any?
    private var coverTask: Task<Void, Never>?
    private var observedItem: AVPlayerItem?
    private var endObserver: NSObjectProtocol?
    private let spotifyQueue = DispatchQueue(label: "SpotiShit.AudioEngine", qos: .userInitiated)
    private let spotifyCanvasQueue = DispatchQueue(label: "SpotiShit.Canvas", qos: .utility)
    private var spotifyTask: Task<Void, Never>?
    private var spotifyTrack: UUID?
    private var spotifyCommandReady = false
    private var spotifyWantsPlay = true
    private var spotifyFinished = false
    private var animatedArtwork: Any?
    private var artworkTask: Task<Void, Never>?
    private var spotifyCanvasTask: Task<Void, Never>?

    private init() {
        let index = documents.appendingPathComponent("tracks.json")
        if let data = try? Data(contentsOf: index) {
            do { tracks = try JSONDecoder().decode([Track].self, from: data) }
            catch { self.error = "Не удалось открыть список треков. \(error.localizedDescription)" }
        }

        currentObserver = player.observe(\.currentItem) { [weak self] _, _ in
            Task { @MainActor in self?.updateCurrent() }
        }
        rateObserver = player.observe(\.timeControlStatus) { [weak self] _, _ in
            Task { @MainActor in
                guard let self, self.spotifyTrack == nil else { return }
                self.playing = self.player.timeControlStatus == .playing
                self.publishNowPlaying()
            }
        }
        endObserver = NotificationCenter.default.addObserver(
            forName: .AVPlayerItemDidPlayToEndTime, object: nil, queue: .main
        ) { [weak self] note in
            guard let item = note.object as? AVPlayerItem else { return }
            Task { @MainActor in
                guard let self, self.spotifyTrack == nil,
                      let id = self.ids[ObjectIdentifier(item)],
                      let next = self.nextTrack(after: id), next.spotifyID != nil else { return }
                self.play(next.id)
            }
        }
        failureObserver = NotificationCenter.default.addObserver(
            forName: .AVPlayerItemFailedToPlayToEndTime, object: nil, queue: .main
        ) { [weak self] note in
            guard let item = note.object as? AVPlayerItem else { return }
            let reason = item.error?.localizedDescription ?? "Проверьте аудиофайл."
            Task { @MainActor in
                guard let self, self.player.currentItem === item else { return }
                self.error = "Не удалось воспроизвести трек. \(reason)"
                self.pause()
            }
        }
        timeObserver = player.addPeriodicTimeObserver(
            forInterval: CMTime(seconds: 0.25, preferredTimescale: 600), queue: .main
        ) { [weak self] time in
            Task { @MainActor in
                guard let self, self.spotifyTrack == nil else { return }
                self.position = time.seconds.isFinite ? time.seconds : 0
                let seconds = self.player.currentItem?.duration.seconds ?? 0
                let newDuration = seconds.isFinite ? seconds : 0
                if self.duration != newDuration {
                    self.duration = newDuration
                    self.publishNowPlaying()
                }
            }
        }
        installRemoteCommands()
    }

    func importAudio(_ urls: [URL]) async throws {
        for source in urls {
            let id = UUID()
            let name = "audio-\(id.uuidString).\(source.pathExtension)"
            let file = try copy(source, as: name)
            let asset = AVURLAsset(url: file)
            do {
                let playable = try await asset.load(.isPlayable)
                let audio = try await asset.loadTracks(withMediaType: .audio)
                guard playable, !audio.isEmpty else { throw ImportError.invalidAudio }
                let metadata = (try? await asset.load(.commonMetadata)) ?? []
                let title = await string(.commonIdentifierTitle, in: metadata)
                    ?? source.deletingPathExtension().lastPathComponent
                let artist = await string(.commonIdentifierArtist, in: metadata) ?? ""
                let item = Track(id: id, title: title, artist: artist, audio: name, canvas: nil)
                try save(tracks + [item])
                if let last = player.items().last,
                   ids[ObjectIdentifier(last)] == tracks.dropLast().last?.id {
                    let queued = AVPlayerItem(url: file)
                    if player.canInsert(queued, after: last) {
                        ids[ObjectIdentifier(queued)] = id
                        player.insert(queued, after: last)
                    }
                }
            } catch {
                try? FileManager.default.removeItem(at: file)
                throw error
            }
        }
    }

    func addSpotifyTrack(from link: String) async throws {
        let track = try await SpotifyAccess.shared.track(from: link)
        if let saved = tracks.first(where: { $0.spotifyID == track.id }) {
            play(saved.id)
            return
        }
        let saved = Track(id: UUID(), title: track.name, artist: track.artists.map(\.name).joined(separator: ", "),
                          audio: "", canvas: nil, spotifyID: track.id,
                          spotifyArtwork: track.album.images.first?.url)
        try save(tracks + [saved])
        play(saved.id)
    }

    func importCanvas(_ source: URL, for id: UUID) async throws {
        let name = "canvas-\(UUID().uuidString).\(source.pathExtension)"
        let file = try copy(source, as: name)
        do {
            let asset = AVURLAsset(url: file)
            let playable = try await asset.load(.isPlayable)
            let video = try await asset.loadTracks(withMediaType: .video)
            guard playable, !video.isEmpty else { throw ImportError.invalidVideo }
            guard let index = tracks.firstIndex(where: { $0.id == id }) else {
                throw ImportError.missingTrack
            }
            var updated = tracks
            let old = updated[index].canvas
            updated[index].canvas = name
            try save(updated)
            if current?.id == id {
                current = updated[index]
                prepareArtwork()
            }
            if let old { try? FileManager.default.removeItem(at: documents.appendingPathComponent(old)) }
        } catch {
            try? FileManager.default.removeItem(at: file)
            throw error
        }
    }

    func canvasURL(for track: Track) -> URL? {
        if let canvas = track.canvas { return documents.appendingPathComponent(canvas) }
        guard track.spotifyID != nil, spotifyTrack == track.id else { return nil }
        return downloadedCanvas
    }

    func play(_ id: UUID) {
        guard let start = tracks.firstIndex(where: { $0.id == id }), activateAudio() else { return }
        stopSpotify()
        player.pause()
        player.removeAllItems()
        ids.removeAll()
        observedItem = nil
        if tracks[start].spotifyID != nil {
            playSpotify(tracks[start])
            return
        }
        for track in tracks[start...].prefix(while: { $0.spotifyID == nil }) {
            let item = AVPlayerItem(url: documents.appendingPathComponent(track.audio))
            let last = player.items().last
            if player.canInsert(item, after: last) {
                ids[ObjectIdentifier(item)] = track.id
                player.insert(item, after: last)
            }
        }
        updateCurrent()
        player.play()
    }

    func resume() {
        if let spotifyTrack {
            guard activateAudio() else { return }
            if spotifyFinished {
                play(spotifyTrack)
            } else {
                spotifyWantsPlay = true
                if spotifyCommandReady { commandSpotify(1) }
            }
            return
        }
        if player.currentItem != nil {
            if activateAudio() { player.play() }
        } else if let first = tracks.first {
            play(first.id)
        }
    }

    func pause() {
        if spotifyTrack != nil {
            spotifyWantsPlay = false
            if spotifyCommandReady { commandSpotify(0) }
        } else {
            player.pause()
        }
    }

    func next() {
        if player.items().count > 1 { player.advanceToNextItem() }
        else if let id = current?.id, let next = nextTrack(after: id) { play(next.id) }
    }

    func previous() {
        guard let id = current?.id, let index = tracks.firstIndex(where: { $0.id == id }) else { return }
        if index == 0 || position > 3 { seek(0) }
        else { play(tracks[index - 1].id) }
    }

    func seek(_ seconds: Double) {
        guard duration > 0 else { return }
        position = min(max(seconds, 0), duration)
        if spotifyTrack != nil {
            commandSpotify(5, milliseconds: UInt64(position * 1000))
        } else {
            player.seek(to: CMTime(seconds: position, preferredTimescale: 600))
        }
        publishNowPlaying()
    }

    private func nextTrack(after id: UUID) -> Track? {
        guard let index = tracks.firstIndex(where: { $0.id == id }), index + 1 < tracks.count else { return nil }
        return tracks[index + 1]
    }

    private func commandSpotify(_ action: Int32, milliseconds: UInt64 = 0) {
        spotifyQueue.async { spotishit_ios_control(action, milliseconds) }
    }

    private func stopSpotify() {
        spotifyTask?.cancel()
        spotifyTask = nil
        spotifyCanvasTask?.cancel()
        spotifyCanvasTask = nil
        downloadedCanvas = nil
        if spotifyTrack != nil { commandSpotify(4) }
        spotifyTrack = nil
        spotifyCommandReady = false
        spotifyFinished = false
    }

    func disconnectSpotify() {
        if spotifyTrack != nil {
            stopSpotify()
            current = nil
            playing = false
            cover = nil
            position = 0
            duration = 0
            coverTask?.cancel()
            prepareArtwork()
        }
        spotifyQueue.async { spotishit_ios_disconnect() }
        SpotifyAccess.shared.signOut()
    }

    private struct SpotifyState: Decodable {
        let status: String
        let track: String?
        let position: Double?
        let duration: Double?
        let error: String?
    }

    private func playSpotify(_ track: Track) {
        guard let spotifyID = track.spotifyID else { return }
        spotifyTrack = track.id
        spotifyWantsPlay = true
        playing = false
        position = 0
        duration = 0
        current = track
        cover = nil
        coverTask?.cancel()
        prepareArtwork()
        if let url = track.spotifyArtwork {
            coverTask = Task { [weak self] in
                let data = try? await URLSession.shared.data(from: url).0
                guard !Task.isCancelled, let self, self.current?.id == track.id, let data else { return }
                self.cover = UIImage(data: data)
                self.publishNowPlaying()
            }
        }
        let cache = URL.cachesDirectory.appendingPathComponent("Spotify").path
        spotifyTask = Task { [weak self] in
            guard let self else { return }
            do {
                let token = try await SpotifyAccess.shared.accessToken()
                try Task.checkCancellation()
                let queue = String(decoding: try JSONEncoder().encode([spotifyID]), as: UTF8.self)
                let failure: String? = await withCheckedContinuation { continuation in
                    spotifyQueue.async {
                        guard let message = spotishit_ios_play(token, queue, cache) else {
                            continuation.resume(returning: nil)
                            return
                        }
                        defer { spotishit_ios_free(message) }
                        continuation.resume(returning: String(cString: message))
                    }
                }
                try Task.checkCancellation()
                if let failure {
                    finishSpotify(error: failure)
                    return
                }
                spotifyCommandReady = true
                loadSpotifyCanvas(for: track, spotifyID: spotifyID)
                var started = false
                while !Task.isCancelled {
                    if let state = readSpotifyState() {
                        if state.track == spotifyID {
                            if state.status == "error" {
                                finishSpotify(error: state.error ?? "Ошибка воспроизведения Spotify.")
                                return
                            }
                            let wasPlaying = playing
                            let oldDuration = duration
                            playing = state.status == "playing" && spotifyWantsPlay
                            position = state.position ?? position
                            duration = state.duration ?? duration
                            if state.status == "playing" {
                                started = true
                                if !spotifyWantsPlay { commandSpotify(0) }
                            }
                            if wasPlaying != playing || oldDuration != duration { publishNowPlaying() }
                        } else if started, state.status == "stopped" {
                            finishSpotify(error: nil)
                            if let next = nextTrack(after: track.id) { play(next.id) }
                            return
                        }
                    }
                    try await Task.sleep(for: .milliseconds(250))
                }
            } catch is CancellationError {
                return
            } catch {
                if !Task.isCancelled { finishSpotify(error: error.localizedDescription) }
            }
        }
    }

    private func loadSpotifyCanvas(for track: Track, spotifyID: String) {
        guard track.canvas == nil else { return }
        let destination = URL.cachesDirectory.appendingPathComponent("spotify-\(spotifyID).mp4")
        spotifyCanvasTask = Task { [weak self] in
            guard let self else { return }
            if !FileManager.default.fileExists(atPath: destination.path) {
                let source: URL? = await withCheckedContinuation { pending in
                    spotifyCanvasQueue.async {
                        guard let raw = spotishit_ios_canvas_url(spotifyID) else {
                            pending.resume(returning: nil)
                            return
                        }
                        defer { spotishit_ios_free(raw) }
                        pending.resume(returning: URL(string: String(cString: raw)))
                    }
                }
                guard !Task.isCancelled, let source else { return }
                do {
                    let request = URLRequest(url: source, timeoutInterval: 12)
                    let (file, response) = try await URLSession.shared.download(for: request)
                    defer { try? FileManager.default.removeItem(at: file) }
                    try Task.checkCancellation()
                    guard let http = response as? HTTPURLResponse, http.statusCode == 200,
                          let bytes = try file.resourceValues(forKeys: [.fileSizeKey]).fileSize,
                          (1...16_777_216).contains(bytes) else { return }
                    let staging = URL.cachesDirectory.appendingPathComponent(UUID().uuidString + ".mp4")
                    defer { try? FileManager.default.removeItem(at: staging) }
                    try FileManager.default.moveItem(at: file, to: staging)
                    let asset = AVURLAsset(url: staging)
                    let video = try await asset.loadTracks(withMediaType: .video)
                    guard try await asset.load(.isPlayable), !video.isEmpty else { return }
                    try Task.checkCancellation()
                    try FileManager.default.moveItem(at: staging, to: destination)
                } catch {
                    return
                }
            }
            guard !Task.isCancelled, self.current == track else { return }
            downloadedCanvas = destination
            prepareArtwork()
        }
    }

    private func readSpotifyState() -> SpotifyState? {
        guard let value = spotishit_ios_state() else { return nil }
        defer { spotishit_ios_free(value) }
        return try? JSONDecoder().decode(SpotifyState.self, from: Data(String(cString: value).utf8))
    }

    private func finishSpotify(error: String?) {
        spotifyFinished = true
        spotifyCommandReady = false
        playing = false
        self.error = error.map { "Spotify. \($0)" }
        publishNowPlaying()
    }

    private func activateAudio() -> Bool {
        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback)
            try session.setActive(true)
            return true
        } catch {
            self.error = "Не удалось запустить звук. \(error.localizedDescription)"
            return false
        }
    }

    private func updateCurrent() {
        guard spotifyTrack == nil else { return }
        let item = player.currentItem
        guard observedItem !== item else { return }
        observedItem = item
        let id = item.flatMap { ids[ObjectIdentifier($0)] }
        position = 0
        duration = 0
        current = tracks.first(where: { $0.id == id })
        cover = nil
        coverTask?.cancel()
        prepareArtwork()
        guard let asset = item?.asset else { return }
        coverTask = Task { [weak self] in
            let metadata = (try? await asset.load(.commonMetadata)) ?? []
            guard let artwork = AVMetadataItem.metadataItems(
                from: metadata, filteredByIdentifier: .commonIdentifierArtwork
            ).first, let data = try? await artwork.load(.dataValue),
                !Task.isCancelled, self?.current?.id == id else { return }
            self?.cover = UIImage(data: data)
            self?.publishNowPlaying()
        }
    }

    private func publishNowPlaying() {
        let center = MPNowPlayingInfoCenter.default()
        guard let current else {
            center.nowPlayingInfo = nil
            return
        }
        var metadata: [String: Any] = [
            MPMediaItemPropertyTitle: current.title,
            MPMediaItemPropertyArtist: current.artist,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: position,
            MPNowPlayingInfoPropertyPlaybackRate: playing ? 1.0 : 0.0
        ]
        if duration > 0 { metadata[MPMediaItemPropertyPlaybackDuration] = duration }
        if let cover {
            metadata[MPMediaItemPropertyArtwork] = MPMediaItemArtwork(boundsSize: cover.size) { _ in cover }
        }
        if #available(iOS 26, *), let artwork = animatedArtwork as? MPMediaItemAnimatedArtwork {
            metadata[MPNowPlayingInfoProperty1x1AnimatedArtwork] = artwork
        }
        center.nowPlayingInfo = metadata
    }

    private func prepareArtwork() {
        artworkTask?.cancel()
        animatedArtwork = nil
        publishNowPlaying()
        guard #available(iOS 26, *), let current, let url = canvasURL(for: current) else { return }
        artworkTask = Task { [weak self] in
            let artwork = await CanvasArtwork.make(from: url)
            guard !Task.isCancelled, let self, self.current == current else { return }
            self.animatedArtwork = artwork
            self.publishNowPlaying()
        }
    }

    private func installRemoteCommands() {
        let center = MPRemoteCommandCenter.shared()
        center.playCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.resume() }
            return .success
        }
        center.pauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.pause() }
            return .success
        }
        center.togglePlayPauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                self.playing ? self.pause() : self.resume()
            }
            return .success
        }
        center.nextTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.next() }
            return .success
        }
        center.previousTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.previous() }
            return .success
        }
        center.changePlaybackPositionCommand.addTarget { [weak self] event in
            guard let event = event as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            let seconds = event.positionTime
            Task { @MainActor in self?.seek(seconds) }
            return .success
        }
    }

    private func copy(_ source: URL, as name: String) throws -> URL {
        let accessed = source.startAccessingSecurityScopedResource()
        defer { if accessed { source.stopAccessingSecurityScopedResource() } }
        let destination = documents.appendingPathComponent(name)
        try FileManager.default.copyItem(at: source, to: destination)
        return destination
    }

    private func save(_ items: [Track]) throws {
        let data = try JSONEncoder().encode(items)
        try data.write(to: documents.appendingPathComponent("tracks.json"), options: .atomic)
        tracks = items
    }

    private func string(_ identifier: AVMetadataIdentifier, in metadata: [AVMetadataItem]) async -> String? {
        guard let item = AVMetadataItem.metadataItems(from: metadata, filteredByIdentifier: identifier).first else {
            return nil
        }
        return try? await item.load(.stringValue)
    }
}

private enum ImportError: LocalizedError {
    case invalidAudio, invalidVideo, missingTrack

    var errorDescription: String? {
        switch self {
        case .invalidAudio: "Файл не содержит поддерживаемой аудиодорожки."
        case .invalidVideo: "Файл не содержит поддерживаемой видеодорожки."
        case .missingTrack: "Трек больше не доступен."
        }
    }
}
