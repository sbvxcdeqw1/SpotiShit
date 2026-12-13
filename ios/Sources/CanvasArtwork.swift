import AVFoundation
import MediaPlayer
import UIKit

@available(iOS 26, *)
enum CanvasArtwork {
    static func make(from source: URL) async -> MPMediaItemAnimatedArtwork? {
        do {
            let video = try await squareVideo(from: source)
            let generator = AVAssetImageGenerator(asset: AVURLAsset(url: video))
            generator.appliesPreferredTrackTransform = true
            generator.maximumSize = CGSize(width: 480, height: 480)
            let frame = try await generator.image(at: .zero).image
            let preview = UIImage(cgImage: frame)
            return MPMediaItemAnimatedArtwork(
                artworkID: source.lastPathComponent,
                previewImageRequestHandler: { _ in preview },
                videoAssetFileURLRequestHandler: { _ in video }
            )
        } catch {
            return nil
        }
    }

    private static func squareVideo(from source: URL) async throws -> URL {
        let output = URL.cachesDirectory
            .appendingPathComponent(source.deletingPathExtension().lastPathComponent + "-artwork.mp4")
        if FileManager.default.fileExists(atPath: output.path) { return output }

        let asset = AVURLAsset(url: source)
        guard let sourceTrack = try await asset.loadTracks(withMediaType: .video).first else {
            throw CocoaError(.fileReadCorruptFile)
        }
        let size = try await sourceTrack.load(.naturalSize)
        let transform = try await sourceTrack.load(.preferredTransform)
        let bounds = CGRect(origin: .zero, size: size).applying(transform).standardized
        guard bounds.width > 0, bounds.height > 0 else { throw CocoaError(.fileReadCorruptFile) }
        if bounds.width == bounds.height { return source }

        let sourceRange = try await sourceTrack.load(.timeRange)
        let length = CMTimeMinimum(sourceRange.duration, CMTime(seconds: 8, preferredTimescale: 600))
        let composition = AVMutableComposition()
        guard let videoTrack = composition.addMutableTrack(withMediaType: .video,
                                                            preferredTrackID: kCMPersistentTrackID_Invalid) else {
            throw CocoaError(.fileWriteUnknown)
        }
        try videoTrack.insertTimeRange(CMTimeRange(start: sourceRange.start, duration: length),
                                       of: sourceTrack, at: .zero)

        let side: CGFloat = 480
        let scale = side / min(bounds.width, bounds.height)
        let crop = transform
            .concatenating(CGAffineTransform(translationX: -bounds.minX, y: -bounds.minY))
            .concatenating(CGAffineTransform(scaleX: scale, y: scale))
            .concatenating(CGAffineTransform(translationX: (side - bounds.width * scale) / 2,
                                             y: (side - bounds.height * scale) / 2))
        let layer = AVMutableVideoCompositionLayerInstruction(assetTrack: videoTrack)
        layer.setTransform(crop, at: .zero)
        let instruction = AVMutableVideoCompositionInstruction()
        instruction.timeRange = CMTimeRange(start: .zero, duration: length)
        instruction.layerInstructions = [layer]
        let render = AVMutableVideoComposition()
        render.renderSize = CGSize(width: side, height: side)
        render.frameDuration = CMTime(value: 1, timescale: 30)
        render.instructions = [instruction]

        guard let exporter = AVAssetExportSession(asset: composition, presetName: AVAssetExportPresetHighestQuality) else {
            throw CocoaError(.fileWriteUnknown)
        }
        exporter.videoComposition = render
        let temporary = URL.cachesDirectory.appendingPathComponent(UUID().uuidString + ".mp4")
        defer { try? FileManager.default.removeItem(at: temporary) }
        try await exporter.export(to: temporary, as: .mp4)
        do {
            try FileManager.default.moveItem(at: temporary, to: output)
        } catch where FileManager.default.fileExists(atPath: output.path) {
            // A second metadata request may have prepared the same asset first.
        }
        return output
    }
}
