# Stream a large terrain

1. Load your existing terrain as in [Paint a terrain](terrain.md).
   On desktop, call `amper_assets::terrain::stream::export(root, &field)?`
   once with an empty directory. Keep the original manifest for painting.
   This exports heights, holes and a baked color page per region.
   Drop the source field after export. Each model owns its color texture.
   Try `cargo run -p amper_render --example terrain -- --stream`.
2. Open the directory once. Keep one render cache per stream.

   ```rust
   use amper_assets::terrain::stream::{Stream, PAGE_BYTES};
   use amper_render::terrain::stream::LandscapeStream;

   let mut land = Stream::open(root, 81 * PAGE_BYTES, 0.7)?;
   let mut cache = LandscapeStream::default();
   let mut problem = None;
   ```

   The last argument limits rise per metre. The budget covers resident
   and pending height, hole, paint and navigation arrays. Allow extra space for
   JSON decoding, bookkeeping and the model on CPU and GPU.
3. After clearing the scene, call both functions every frame.

   ```rust
   let (ready, error) = match land.update([eye.x, eye.z], 4) {
       Ok(ready) => (ready, None),
       Err(error) => (false, Some(error.to_string())),
   };
   // Some errors last until you act on them. Report each one once.
   if let Some(error) = error.as_ref().filter(|_| error != problem) {
       eprintln!("Terrain unavailable ({error})");
   }
   problem = error;
   cache.draw(&mut assets, &mut scene, &land, eye, preset, webgl2)?;
   ```

   Native builds use a mesh worker. Poll `cache.ready(&land)` after drawing
   if you need a still image. Wait for both the stream and cache.
   See [Stream in a browser](stream-web.md) for the browser budget.

   Radius four requests a nine by nine square. Nearest chunks win when
   the budget is smaller. Up to four reads run through a background worker.
   An empty selection returns false. Check both `ready` and
   `land.height_at(x, z).is_some()` before spawning a player. A missing
   or damaged region returns an error. Repair it before retrying. Use the normal asset upload
   path. Call `cache.clear(&mut assets)` when leaving the world.
   High, Medium and Mobile keep full detail within three, two and one
   chunk widths. WebGL2 uses Mobile distances. Browser streams fetch up to four regions at a time.
   A request is made again once no download has received a byte for a minute. A slow connection
   may take longer than that while bytes keep coming.
   Keep drawing after a page error. Other pages keep loading. While the
   page stays in range, `update` retries after one second and doubles the
   delay on each failure up to thirty seconds. It reports the first error
   of the frame. On desktop, handle a stopped worker by reopening the stream
   and a full budget of unsaved edits by saving them.
   The outer vertices always match even when the interior skips samples.
4. Query `land.height_at(x, z)` in metres. Holes and missing cells return
   `None`. Use `land.walkable([i, j])` for a global cell or read a page's
   `walkable_cells()` in row order. These are ground and slope queries.
   Your movement code supplies agent clearance and path search.
5. On desktop, set sample heights and cut or fill cells in one batch.
   `land.edit(&[([32, 7], 4.5)], &[([33, 7], true)])?` raises a shared
   sample to 4.5 metres and cuts a hole. Load both sides first. A corner needs four
   pages. Increase the budget if the edit exceeds capacity. Collision
   and walkability change immediately. Draw again to replace the meshes.
   Call `land.save()?` outside the frame loop before moving away or closing.
   Browser streams reject both edits and saves.
   Unsaved pages stay pinned. Save before they crowd out the requested pages. Saving stages dirty files with a `.next`
   extension. Each staged file and the journal are flushed to disk before
   their renames, and on Linux and macOS the folder too. If a save stops after publishing `pending.json`, the next
   open or save finishes those replacements. If `pending.json` cannot be
   read, it fails with an error that names the file, and deletes nothing.
   Keep the journal and staged files together. This handles interrupted processes, not hardware failure.
6. To generate terrain directly, use `stream::generate` with chunk counts,
   spacing, a height function and a hole function. The index
   `regions.json` contains `{"version":1,"chunks":[125,125],"spacing":1.0}`
   for a 4 km square. Each `x-z.json` holds 33 by 33 floating point
   `heights` and 32 by 32 boolean `holes`. Optional `paint` holds
   33 by 33 RGBA texels as a flat byte array. Reserve 10,760 bytes per
   page even when paint is absent. X increases first. Keep shared
   edges identical. Only one writer should use a directory.
7. Run `cargo test -p amper_render --lib crossing_4km -- --ignored --nocapture`.
   The benchmark moves two metres per frame after preload. It counts missing ground
   frames and prints CPU update and draw
   submission times, peak page bytes and estimated vertex and index bytes.
   It excludes display, GPU execution and time between frames.
