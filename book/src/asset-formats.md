# Asset formats

Use the [art pipeline](art-pipeline.md) to produce a model, then check its mesh and animation data against the client spec.

## Browser downloads

Serve assets with a strong `ETag` and expose that header to the browser for cross-origin requests.
After an interruption, the loader continues a partial file only when the strong tag and length
metadata match. Otherwise it stops the load and offers a reload.

## Renderer specification

{{#include ../../docs/specs/client.md:asset-formats}}
