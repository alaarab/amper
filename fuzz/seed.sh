#!/usr/bin/env bash
# Copy example files from the repository into fuzz/corpus as starting inputs.
set -euo pipefail
cd "$(dirname "$0")/.."
c=fuzz/corpus
mkdir -p $c/{net,ticket,save,texture,model,asset_json,scene,update}
cp crates/amper_client/examples/skinned_character/robot.glb tests/art/bobbin/export/bobbin.glb $c/model/
find examples -name '*.png' -size -40k | head -3 | xargs -r cp -t $c/texture/
find examples -path '*scenes*' -name '*.json' -size -20k | head -3 | xargs -r cp -t $c/scene/
printf 'apt1.k1.eyJ4IjoxfQ.AAAA' > $c/ticket/seed
find examples crates -name '*.ktx2' -size -60k | head -2 | xargs -r cp -t $c/texture/
find examples crates -name '*.apak' -size -100k | head -2 | xargs -r cp -t $c/model/
find examples crates templates -name '*.material.json' -size -10k | head -3 | xargs -r cp -t $c/asset_json/
find examples crates templates -name '*.anim.json' -size -20k | head -2 | xargs -r cp -t $c/asset_json/
find examples crates templates -name '*.prefab.json' -size -20k | head -3 | xargs -r cp -t $c/scene/
cp crates/amper_client/src/intro/Alegreya-Bold.ttf $c/asset_json/
printf '{"version":"v1","files":[{"path":"game","size":1,"sha256":"%s"}]}' "$(printf 'a%.0s' {1..64})" > $c/update/seed
printf 'amper-side-file-v1 1 %s\n[]' "$(printf 'a%.0s' {1..128})" > $c/update/side
printf '{"format":1}' > $c/save/seed
