import Metal
import QuartzCore
import simd

/// Draws the remote desktop, and the pointer over it, into a `CAMetalLayer`.
///
/// The desktop is one texture the size of the remote screen. Changed
/// rectangles are copied into it as they arrive -- on the core's event
/// thread, straight from `RemoteDesktop.pixels`, whose BGRX bytes are this
/// texture's format exactly -- and the view draws it once per display
/// refresh while anything has changed. Drawing is one textured quad scaled
/// and placed by the viewport, so zooming and panning cost nothing but the
/// numbers.
final class Renderer: @unchecked Sendable {
    let device: MTLDevice
    private let queue: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState
    private let smooth: MTLSamplerState
    private let sharp: MTLSamplerState

    /// Guards the textures and the dirty flag, which the event thread and the
    /// main thread both touch.
    private let lock = NSLock()
    private var desktop: MTLTexture?
    private var pointer: MTLTexture?
    private var hotspot = SIMD2<Float>(0, 0)
    /// The computer hid its pointer: nothing is drawn, not even the arrow.
    private var hidden = false
    /// A standard arrow, for a session whose computer has said nothing of
    /// its pointer: a Mac over VNC sends no shape, and draws none into the
    /// picture, and a pointer moved like a trackpad's must be seen to be
    /// used. Made on first use.
    private lazy var arrow: MTLTexture? = Self.arrowTexture(device: device)
    /// The desktop's scaling, in percent: see `pointerPointsPerPixel`.
    private var desktopScale: UInt32 = 100
    private var dirty = true

    /// How many points one of the pointer's pixels is drawn as. At its own
    /// size, which is what it is drawn at while the desktop is zoomed out,
    /// so it stays findable: one point per pixel for a desktop at 100%, as
    /// a LynxRDP desktop is, and for Windows its scaling undone -- at 200%
    /// Windows sends 64-pixel pointers for its 32-unit arrow, which are 32
    /// points, the size the Mac shows them. Zoomed in past that, the
    /// pointer is magnified with the desktop.
    static func pointerPointsPerPixel(zoom: CGFloat, desktopScale: UInt32) -> Float {
        max(100 / Float(max(desktopScale, 1)), Float(zoom))
    }

    init?() {
        guard let device = MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue(),
              let library = try? device.makeLibrary(source: shaderSource, options: nil) else { return nil }
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = library.makeFunction(name: "quad_vertex")
        descriptor.fragmentFunction = library.makeFunction(name: "quad_fragment")
        let colour = descriptor.colorAttachments[0]!
        colour.pixelFormat = .bgra8Unorm
        // The pointer's pixels are premultiplied.
        colour.isBlendingEnabled = true
        colour.sourceRGBBlendFactor = .one
        colour.sourceAlphaBlendFactor = .one
        colour.destinationRGBBlendFactor = .oneMinusSourceAlpha
        colour.destinationAlphaBlendFactor = .oneMinusSourceAlpha
        guard let pipeline = try? device.makeRenderPipelineState(descriptor: descriptor) else { return nil }
        let sampler = MTLSamplerDescriptor()
        sampler.minFilter = .linear
        sampler.magFilter = .linear
        guard let smooth = device.makeSamplerState(descriptor: sampler) else { return nil }
        // Magnified text stays crisp with nearest-neighbour, which is what a
        // remote desktop is mostly made of.
        sampler.magFilter = .nearest
        guard let sharp = device.makeSamplerState(descriptor: sampler) else { return nil }
        self.device = device
        self.queue = queue
        self.pipeline = pipeline
        self.smooth = smooth
        self.sharp = sharp
    }

    /// A new desktop size: a new texture, black until the first frame.
    func resize(width: Int, height: Int) {
        guard width > 0, height > 0 else { return }
        let d = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .bgra8Unorm, width: width, height: height, mipmapped: false)
        d.usage = .shaderRead
        d.storageMode = .shared
        let texture = device.makeTexture(descriptor: d)
        if let texture {
            let black = [UInt8](repeating: 0, count: width * 4)
            black.withUnsafeBytes { row in
                for y in 0..<height {
                    texture.replace(region: MTLRegionMake2D(0, y, width, 1), mipmapLevel: 0,
                                    withBytes: row.baseAddress!, bytesPerRow: width * 4)
                }
            }
        }
        lock.lock()
        desktop = texture
        dirty = true
        lock.unlock()
    }

    /// Copy changed pixels in: BGRX bytes, `width` pixels to a row.
    func update(x: Int, y: Int, width: Int, height: Int, bytes: Data) {
        guard width > 0, height > 0, bytes.count >= width * height * 4 else { return }
        lock.lock()
        defer { lock.unlock() }
        guard let texture = desktop,
              x + width <= texture.width, y + height <= texture.height else { return }
        bytes.withUnsafeBytes { raw in
            texture.replace(region: MTLRegionMake2D(x, y, width, height), mipmapLevel: 0,
                            withBytes: raw.baseAddress!, bytesPerRow: width * 4)
        }
        dirty = true
    }

    /// The desktop's scaling, in percent, which the pointer is drawn to
    /// suit: Windows' for a Windows desktop, 100 otherwise.
    func setDesktopScale(_ percent: UInt32) {
        lock.lock()
        desktopScale = percent
        dirty = true
        lock.unlock()
    }

    /// A new pointer image. An empty one is the computer hiding its pointer;
    /// `nil` is not knowing it, and the arrow stands in.
    func setPointer(_ cursor: Cursor?) {
        var texture: MTLTexture?
        if let cursor, cursor.width > 0, cursor.height > 0,
           cursor.bgra.count >= Int(cursor.width * cursor.height) * 4 {
            let d = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: .bgra8Unorm, width: Int(cursor.width), height: Int(cursor.height), mipmapped: false)
            d.usage = .shaderRead
            texture = device.makeTexture(descriptor: d)
            cursor.bgra.withUnsafeBytes { raw in
                texture?.replace(region: MTLRegionMake2D(0, 0, Int(cursor.width), Int(cursor.height)),
                                 mipmapLevel: 0, withBytes: raw.baseAddress!, bytesPerRow: Int(cursor.width) * 4)
            }
        }
        lock.lock()
        pointer = texture
        hidden = cursor != nil && texture == nil
        hotspot = SIMD2(Float(cursor?.hotX ?? 0), Float(cursor?.hotY ?? 0))
        dirty = true
        lock.unlock()
    }

    /// The arrow's shape: white, outlined in black, as a desktop's.
    static let arrowRows = [
        "X..........",
        "XX.........",
        "XOX........",
        "XOOX.......",
        "XOOOX......",
        "XOOOOX.....",
        "XOOOOOX....",
        "XOOOOOOX...",
        "XOOOOOOOX..",
        "XOOOOOOOOX.",
        "XOOOOOOOOOX",
        "XOOOOOOXXXX",
        "XOOOXOOX...",
        "XOOXXOOX...",
        "XOX..XOOX..",
        "XX...XOOX..",
        "X.....XOOX.",
        "......XOOX.",
        ".......XX..",
    ]

    /// The arrow as BGRA bytes, premultiplied, row by row.
    static func arrowPixels() -> (width: Int, height: Int, bgra: [UInt8]) {
        let width = arrowRows[0].count
        var bgra: [UInt8] = []
        for row in arrowRows {
            for c in row {
                switch c {
                case "X": bgra += [0, 0, 0, 255]
                case "O": bgra += [255, 255, 255, 255]
                default: bgra += [0, 0, 0, 0]
                }
            }
        }
        return (width, arrowRows.count, bgra)
    }

    private static func arrowTexture(device: MTLDevice) -> MTLTexture? {
        let (w, h, bgra) = arrowPixels()
        let d = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
        d.usage = .shaderRead
        let texture = device.makeTexture(descriptor: d)
        bgra.withUnsafeBytes { raw in
            texture?.replace(region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0,
                             withBytes: raw.baseAddress!, bytesPerRow: w * 4)
        }
        return texture
    }

    /// Something must be drawn again even though no pixel changed: the
    /// viewport or the pointer moved.
    func invalidate() {
        lock.lock()
        dirty = true
        lock.unlock()
    }

    /// Draw if anything changed. `scale` is drawable pixels per point;
    /// `pointerAt` is the pointer's desktop position, or `nil` to hide it.
    func drawIfNeeded(in layer: CAMetalLayer, viewport: Viewport, scale: CGFloat, pointerAt: CGPoint?) {
        lock.lock()
        let needed = dirty
        dirty = false
        let desktop = self.desktop
        // The computer's pointer, or the arrow while it has said nothing --
        // drawn as a pointer at 100%, a point a pixel, being ours.
        let standIn = self.pointer == nil && !hidden
        let pointer = standIn ? arrow : self.pointer
        let hotspot = standIn ? SIMD2<Float>(0, 0) : self.hotspot
        let desktopScale = standIn ? 100 : self.desktopScale
        lock.unlock()
        guard needed, let drawable = layer.nextDrawable(),
              let buffer = queue.makeCommandBuffer() else { return }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].storeAction = .store
        pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        guard let encoder = buffer.makeRenderCommandEncoder(descriptor: pass) else { return }
        encoder.setRenderPipelineState(pipeline)
        let size = SIMD2<Float>(Float(drawable.texture.width), Float(drawable.texture.height))
        let s = Float(scale)
        let zoom = Float(viewport.zoom)
        if let desktop {
            var quad = QuadUniforms(
                origin: SIMD2(Float(viewport.origin.x), Float(viewport.origin.y)) * s,
                size: SIMD2(Float(desktop.width), Float(desktop.height)) * zoom * s,
                drawable: size, opaque: 1)
            encoder.setVertexBytes(&quad, length: MemoryLayout<QuadUniforms>.stride, index: 0)
            encoder.setFragmentBytes(&quad, length: MemoryLayout<QuadUniforms>.stride, index: 0)
            encoder.setFragmentTexture(desktop, index: 0)
            encoder.setFragmentSamplerState(viewport.zoom >= 1 ? sharp : smooth, index: 0)
            encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }
        if let pointer, let at = pointerAt {
            let p = viewport.toView(at)
            let pointerScale = Self.pointerPointsPerPixel(zoom: viewport.zoom, desktopScale: desktopScale) * s
            var quad = QuadUniforms(
                origin: SIMD2(Float(p.x) * s, Float(p.y) * s) - hotspot * pointerScale,
                size: SIMD2(Float(pointer.width), Float(pointer.height)) * pointerScale,
                drawable: size, opaque: 0)
            encoder.setVertexBytes(&quad, length: MemoryLayout<QuadUniforms>.stride, index: 0)
            encoder.setFragmentBytes(&quad, length: MemoryLayout<QuadUniforms>.stride, index: 0)
            encoder.setFragmentTexture(pointer, index: 0)
            encoder.setFragmentSamplerState(smooth, index: 0)
            encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }
        encoder.endEncoding()
        buffer.present(drawable)
        buffer.commit()
    }
}

/// `Quad` in Shaders.metal, laid out to match.
private struct QuadUniforms {
    var origin: SIMD2<Float>
    var size: SIMD2<Float>
    var drawable: SIMD2<Float>
    var opaque: Float
}

/// The shaders, compiled when the renderer is made rather than at build
/// time: two small functions cost a few milliseconds once per session, and
/// in return building the app needs no Metal toolchain, which Xcode no
/// longer installs by default. `Quad` must match `QuadUniforms` above.
private let shaderSource = """
#include <metal_stdlib>
using namespace metal;

// One textured rectangle, placed in drawable pixels: the desktop, or the
// pointer drawn over it.
struct Quad {
    float2 origin;    // top-left, in drawable pixels
    float2 size;      // in drawable pixels
    float2 drawable;  // the drawable's size
    float opaque;     // 1 for the desktop, whose fourth byte is not alpha
};

struct Vertex {
    float4 position [[position]];
    float2 uv;
};

vertex Vertex quad_vertex(uint vid [[vertex_id]], constant Quad &q [[buffer(0)]]) {
    // A four-vertex triangle strip: (0,0), (1,0), (0,1), (1,1).
    float2 corner = float2(float(vid & 1), float(vid >> 1));
    float2 p = q.origin + corner * q.size;
    Vertex out;
    out.position = float4(p.x / q.drawable.x * 2.0 - 1.0, 1.0 - p.y / q.drawable.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fragment float4 quad_fragment(Vertex in [[stage_in]],
                              texture2d<float> image [[texture(0)]],
                              sampler smp [[sampler(0)]],
                              constant Quad &q [[buffer(0)]]) {
    float4 c = image.sample(smp, in.uv);
    // The desktop's pixels are BGRX: the fourth byte is padding, not alpha.
    return q.opaque > 0.5 ? float4(c.rgb, 1.0) : c;
}
"""
