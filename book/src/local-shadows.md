# Cast shadows from a lamp

1. Place a floor under a box. Use a lit material that receives local light.
   Give the box a shadow pass. The stock shadowed material includes one.
2. Submit the lamp each frame. Keep its ID when it moves.
   Use a different ID for each lamp.

   ```rust
   use amper_render::PointLight;
   use glam::Vec3;

   let lamp = PointLight {
       position: Vec3::new(0.0, 3.0, 0.0),
       color: [1.0, 0.8, 0.6],
       intensity: 12.0,
       radius: 6.0,
   };
   scene.shadowed_spot_light(17, lamp, -Vec3::Y, 0.5);
   ```

3. Turn the lamp. The last argument is the outer half angle in radians.
   The light fades over the outer tenth of the cosine interval.
   To widen the fade to 0.2 radians, call
   `scene.spot_light_with_penumbra(lamp, -Vec3::Y, 0.5, 0.2, Some(17))`.
   Use `None` to skip the shadow.
   To light all directions, replace the call with
   `scene.shadowed_point_light(17, lamp)`.
4. In the editor, set the Light field `kind` to `spot`. Add a numeric
   `cone` and a Boolean `shadows` set to true. The optional numeric
   `penumbra` sets the inward fade in radians. Select the lamp.
   The gold outline follows local negative Z. The rim shows where the
   cone meets the range limit.
5. Check your lowest preset. High keeps up to 12 faces at 512 pixels
   per side. Medium keeps six at 256 pixels. A point needs
   six faces together. A spot needs one face below about 89.43 degrees
   and six for wider cones. The atlas takes 12 MiB on High and
   2 MiB on Medium, from the first frame a light casts a shadow. A game
   without such lights never allocates it. Other lamps still
   shine within the light limit. Mobile and GL skip local shadows.
   The default light limits are 32 on High, eight on Medium and four on Mobile.

## Keep still lamps cheap

A face is drawn again only when something in it changed: the place or range of
the lamp, or an object that joined, left, moved or changed its shape. An object also
changes its shape when the camera picks another detail level for it. Colour and
brightness of a lamp cost nothing here as long as the lamp keeps its tiles. A
brighter lamp can take the tiles of another one. A face with one of these objects in
reach is drawn in every frame: skinned characters, instance groups, cutout
materials, and materials whose shadow pass has a fragment stage, its own vertex
stage or a shader graph that moves vertices. Finding out what changed still
tests every object against the view of each face.

## When a shadow is missing

1. Check the light list first. The scene keeps every light. Each view then picks
   from the lights that reach its picture, so a bright lamp out of view never
   takes the place of a visible one. Lower IDs win
   ties between shadow requests. Only one request per ID gets a shadow.
2. Check the range. The atlas skips lights whose range misses the camera
   frustum. Existing shadows get a 10% priority advantage before the preset limit applies.
3. Move the caster away from the bulb. The near plane is 0.2% of the range.
   Use a shorter range if a nearby caster gets clipped.
4. Check the material. Local shadows affect stock surfaces. Volumetric fog
   still receives unshadowed local light.
