# Scale a selection and inspect keys

1. Open a scene and select a mesh. Press R for Scale.
2. Drag a colored square between two axes to scale both. Drag away from the center to grow the selection. For one object, press L to use Local space and keep its third scale value fixed. In Global space a rotated object can change all three local values. The editor projects the stretch onto the local axes and drops shear.
3. Click the three dots beside Snap. Enter a step and press Enter. The desktop editor saves the steps and the Snap or Free choice beside project.json in project.snap.json. Move uses scene units. Rotation uses degrees. A scale step of 0.25 means 25%. Hold Ctrl to invert snapping. Shift divides move steps by ten, rotation by three and scale by two.
4. Drag the compass in the top right to orbit. Click an axis to align the camera. Click the center to switch projection.
5. Hover over a transform value to read its full precision at the bottom of the inspector.
6. Press F8 for tracks. Hover over a track name to read the node path and property in the footer.
7. A number in a track counts close keys. Click the count to select the group. Hold Ctrl and scroll over the keys to zoom down to fractional frames. Drag the bar under the tracks to pan. Click Fit to see the whole clip.
