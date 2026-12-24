// Builds every pipeline in a manifest from crates/amper_render/tests/metal.rs with this Mac's driver,
// optimized for speed as wgpu does. Prints one line per pipeline; exits 1 when one fails.
import Foundation
import Metal

guard CommandLine.arguments.count == 2, let device = MTLCreateSystemDefaultDevice() else {
    print("usage: pipelines DIR (needs a Metal device)")
    exit(2)
}
let dir = URL(fileURLWithPath: CommandLine.arguments[1])

func function(_ file: String, _ name: String) throws -> MTLFunction {
    let options = MTLCompileOptions()
    options.languageVersion = .version3_1
    let source = try String(contentsOf: dir.appendingPathComponent(file), encoding: .utf8)
    let library = try device.makeLibrary(source: source, options: options)
    guard let function = library.makeFunction(name: name) else {
        throw NSError(domain: "no function \(name)", code: 1)
    }
    return function
}

print("\(device.name), macOS \(ProcessInfo.processInfo.operatingSystemVersionString)")
let manifest = try String(contentsOf: dir.appendingPathComponent("manifest.txt"), encoding: .utf8)
var failed = 0
var built = 0
for line in manifest.split(separator: "\n") {
    let f = line.split(separator: " ").map(String.init)
    do {
        let pipeline = MTLRenderPipelineDescriptor()
        pipeline.vertexFunction = try function(f[0], f[1])
        pipeline.fragmentFunction = try function(f[2], f[3])
        for i in 0..<Int(f[4])! { pipeline.colorAttachments[i].pixelFormat = .rgba16Float }
        pipeline.depthAttachmentPixelFormat = .depth32Float
        _ = try device.makeRenderPipelineState(descriptor: pipeline)
        built += 1
    } catch {
        failed += 1
        print("FAILED \(f[2]): \(String("\(error)".prefix(400)))")
    }
}
print("\(built) pipelines built, \(failed) failed")
exit(failed > 0 || built == 0 ? 1 : 0)
