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
    @Published var error: String?

    private let player = AVQueuePlayer()
    private let documents = URL.documentsDirectory
    private var ids: [ObjectIdentifier: UUID] = [:]
    private var currentObserver: NSKeyValueObservation?
    private var rateObserver: NSKeyValueObservation?
    private var failureObserver: NSObjectProtocol?
    private var timeObserver: Any?
    private var coverTask: Task<Void, Never>?
    private weak var observedItem: AVPlayerItem?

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
                guard let self else { return }
                self.playing = self.player.timeControlStatus == .playing
                self.publishNowPlaying()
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
                guard let self else { return }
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
                if let last = player.items().last {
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
            if current?.id == id { current = updated[index] }
            if let old { try? FileManager.default.removeItem(at: documents.appendingPathComponent(old)) }
        } catch {
            try? FileManager.default.removeItem(at: file)
            throw error
        }
    }

    func canvasURL(for track: Track) -> URL? {
        track.canvas.map { documents.appendingPathComponent($0) }
    }

    func play(_ id: UUID) {
        guard let start = tracks.firstIndex(where: { $0.id == id }), activateAudio() else { return }
        player.removeAllItems()
        ids.removeAll()
        for track in tracks[start...] {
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
        if player.currentItem != nil {
            if activateAudio() { player.play() }
        } else if let first = tracks.first {
            play(first.id)
        }
    }

    func pause() { player.pause() }

    func next() {
        if player.items().count > 1 { player.advanceToNextItem() }
    }

    func previous() {
        guard let id = current?.id, let index = tracks.firstIndex(where: { $0.id == id }) else { return }
        if index == 0 || position > 3 { seek(0) }
        else { play(tracks[index - 1].id) }
    }

    func seek(_ seconds: Double) {
        guard duration > 0 else { return }
        position = min(max(seconds, 0), duration)
        player.seek(to: CMTime(seconds: position, preferredTimescale: 600))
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
        let item = player.currentItem
        guard observedItem !== item else { return }
        observedItem = item
        let id = item.flatMap { ids[ObjectIdentifier($0)] }
        position = 0
        duration = 0
        current = tracks.first(where: { $0.id == id })
        cover = nil
        coverTask?.cancel()
        publishNowPlaying()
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
            MPNowPlayingInfoPropertyPlaybackRate: playing ? player.rate : 0
        ]
        if duration > 0 { metadata[MPMediaItemPropertyPlaybackDuration] = duration }
        if let cover {
            metadata[MPMediaItemPropertyArtwork] = MPMediaItemArtwork(boundsSize: cover.size) { _ in cover }
        }
        center.nowPlayingInfo = metadata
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
