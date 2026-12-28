# Stylised characters

Draw a character in flat light with one step into a painted shadow. Nothing changes for models that do not ask for it.

![Three busts with one soft shadow edge, a warm shadow on the face and one band on the hair](images/stylised-characters.png)

```rust
use amper_client::render::{FaceShadow, Stylised};

let hero = ModelId(2);
setup.set_stylised(hero, Stylised {
    shadow: [0.55, 0.42, 0.5],
    rim_pixels: 1.,
    ..Default::default()
});
setup.set_stylised_material(hero, "face", Stylised {
    shadow: [0.74, 0.5, 0.47],
    face: Some(FaceShadow { joint: Some(head), ..Default::default() }),
    ignore_casters: 1.5,
    ..Default::default()
});
setup.set_stylised_material(hero, "eyes", Stylised { unlit: true, ..Default::default() });
```

`set_stylised` holds for every material of the model. `set_stylised_material` takes the name of one material and wins over it. Set both before the renderer is made.

## The step

`shadow` multiplies the base colour where the sun does not reach. Pick a colour, not a grey: red-brown for skin, blue or violet for cloth. `step` moves the edge round the form. `softness` is half its width. The normal map and edited vertex normals both move the edge. An occlusion texture darkens what lies deep first.

The sky, the sun and indirect light are one even tone. Lamps and the extra lights add their own step on top. Stylised materials skip the normals prepass. Screen-space occlusion reconstructed from depth can still shade the figure. They still cast shadows and still fall into the shadow of a house. `ignore_casters` skips casters nearer than that many metres, so that hair draws no ragged shadow on a cheek.

## The face

Normals give a face ugly shadows. Paint one map instead and set it as the occlusion texture of the face material. It is linear, and the shader reads red.

Paint for a sun on the side of `right`. A texel holds how far round the head the sun can go before the texel falls into shadow. White stays lit until the sun is behind the head. Mid grey goes dark when the sun is level with the ear. Black is dark as soon as the sun leaves the centre. Keep the values smooth, because each step in the map is a step on the face. Paint a small dark patch beside the nose. A bright patch inside the shadow reads as a stray spot, so leave it out.

For a sun on the other side the shader mirrors U around 0.5. The two halves of the face must mirror in UV0 as well.

`forward` and `right` are axes in the bind pose. The default looks along +Z with the right side at −X. `joint` is the index of the head in the skin, and the axes then follow every animation. A skinned model needs it. Without it the axes follow the instance transform.

## Rim, hair and eyes

- `rim_pixels` is the width of a light line along the silhouette, on the sunny side only. It keeps its width at any distance and fades out on thin round forms. Give loose flat strands a material of their own with `rim_pixels: 0.`, or the line breaks into dots there. `rim` is its colour. It follows the smooth normals, so a flat side has none.
- `band_width` turns on one highlight across the hair. It runs across the mesh tangent and follows the camera. Set `flow_degrees` in the material's [lobes](material-lobes.md) to 90 if the strands run along the bitangent. `band_shift` moves it up or down.
- `unlit` shows the base colour as it is. Use it for eyes and drawn lines.

## Ink

`ink_pixels` draws a thin line where one form lies over another: under a chin, along a fringe, round a sleeve in front of a coat. The line lies on the form behind. `ink` is its colour. `ink_gap` is how many metres the front form must stand above the other. Forty times that is too far apart and gets no line. Two forms that meet in a sharp crease get one without a gap.

The line needs the scene depth and an extra draw for each opaque or masked stylised part. Once one material asks for ink, all stylised models share this pass. Parts with zero width skip rasterisation. Blended materials receive no ink. The outer edge of the figure gets no ink. Add a line around the figure with [`with_screen_outline`](animated-characters.md) or draw it as an inverted hull in the model.

## Limits

- Vertex colours are imported with the model, but this shading does not use them. Put masks in the occlusion texture.
- Metalness, roughness, reflections and the other lobes are ignored.
- The settings are fixed when the renderer is made.

The bench draws the picture above. Use `--clip 180` to see the sun cross the faces.

```sh
cargo run --release -p amper_client --example look_points -- --point drawn --on stylised,ink --out .scratch/drawn
```

Three busts that fill a 1080p picture take 0.28 ms on a desktop card on High and 0.40 ms with ink. Stock PBR takes 0.36 ms there.
