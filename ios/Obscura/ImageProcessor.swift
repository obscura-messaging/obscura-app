import ImageIO
import UIKit
import UniformTypeIdentifiers

enum ImageProcessor {
    struct Output {
        let path: String
        let width: Int
        let height: Int
    }

    private struct Failure: LocalizedError {
        let errorDescription: String?

        init(_ message: String) {
            errorDescription = message
        }
    }

    /// Re-encode the image at `srcPath` as JPEG so its largest side is ≤ `maxDim`.
    /// EXIF orientation is baked into the output (ThumbnailWithTransform); peak
    /// memory is bounded by ImageIO's thumbnail decode. Source is untouched.
    static func resize(srcPath: String, maxDim: Int, quality: Int) throws -> Output {
        guard maxDim > 0 else { throw Failure("maxDim must be > 0") }
        guard let srcURL = AppFiles.confine(srcPath) else {
            throw Failure("File path is outside allowed app directories")
        }
        guard let src = CGImageSourceCreateWithURL(srcURL as CFURL, nil) else {
            throw Failure("cannot read image at \(srcPath)")
        }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: maxDim,
            kCGImageSourceCreateThumbnailWithTransform: true, // bake EXIF orientation
        ]
        guard let thumb = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else {
            throw Failure("resize failed (corrupt or out of memory)")
        }
        let outURL = outputURL()
        guard let dest = CGImageDestinationCreateWithURL(
            outURL as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
            throw Failure("cannot create JPEG destination")
        }
        CGImageDestinationAddImage(dest, thumb, [
            kCGImageDestinationLossyCompressionQuality: Double(max(1, min(100, quality))) / 100.0
        ] as CFDictionary)
        guard CGImageDestinationFinalize(dest) else { throw Failure("failed to encode JPEG") }
        return Output(path: outURL.path, width: thumb.width, height: thumb.height)
    }

    /// Generate a simple test image (emulator / no-camera fallback in CameraScreen).
    @MainActor
    static func writeTestImage(width: Int, height: Int) throws -> Output {
        guard width > 0, height > 0, width <= 8192, height <= 8192 else {
            throw Failure("invalid dimensions")
        }
        let size = CGSize(width: width, height: height)
        let img = UIGraphicsImageRenderer(size: size).image { ctx in
            UIColor.systemIndigo.setFill()
            ctx.fill(CGRect(origin: .zero, size: size))
            UIColor.white.setStroke()
            let path = UIBezierPath()
            path.move(to: .zero)
            path.addLine(to: CGPoint(x: size.width, y: size.height))
            path.lineWidth = 4
            path.stroke()
        }
        guard let data = img.jpegData(compressionQuality: 0.9) else {
            throw Failure("failed to encode test image")
        }
        let outURL = outputURL()
        try data.write(to: outURL, options: .atomic)
        return Output(path: outURL.path, width: width, height: height)
    }

    private static func outputURL() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID().uuidString).jpg")
    }
}
