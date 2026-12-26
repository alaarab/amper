# Asset formats

Use the [art pipeline](art-pipeline.md) to produce a model, then check its mesh and animation data against the client spec.

When glTF primitives share vertex data, each keeps its referenced vertices in source order.
Bounds and texture coordinate ranges are local to that primitive. The decoded vertices, indices,
second UVs and vertex colours together have a 256 MiB limit across the model.
Packs allow up to eight colour sets per primitive, each with one RGBA value per vertex.

For GLB models, the native asset worker builds a full mip chain for each PNG using the same
colour, normal or data filtering as packing. The browser loader only reduces PNGs that exceed
2048 pixels on either axis. Synchronous import and `read_model` keep the original PNG level.

## Browser downloads

Serve assets with an `ETag` or a `Last-Modified` date. For cross-origin requests the browser hides the
`ETag` unless the server exposes it. After an interruption, the loader continues a partial file only
when the tag, the date and the length are the same as before and there is at least a tag or a date. Otherwise it stops the load and offers a reload. Unloading or replacing a GLB
also cancels its animation sidecar download, including retries for the adjacent `.anim.json`.

When CPU pixels may have been released, use `Texture::try_generate_mips` to
detect missing pixels. `generate_mips` leaves the texture unchanged in that
case. `cap_size` returns an error if it needs those pixels to build a level.

## Renderer specification

{{#include ../../docs/specs/client.md:asset-formats}}
