# Set collision layers

1. Select a body with a Collider. In **Layer**, click **None** and then **1**.
   The collider now belongs to layer 1.
2. In **Mask**, click **None** and then **2**. This body looks for layer 2.
3. Give a second collider layer 2 and include layer 1 in its mask.
   Both masks must allow the pair.
4. Click **...** to see layers 17 through 32. Blue cells are on.
   **All** enables all 32 layers. **Invert** flips every cell, including hidden ones.
5. Select both bodies. Amber cells differ. Click one to enable it on both.
   Undo once to restore both masks.
6. Drag a yellow handle to resize a collider. Follow its line back to the face.
7. Add a Joint and choose Hinge or Slider to edit its axis.
   Choose Spring to set rest length, stiffness and damping.
   Fixed and Ball use neither control.

Layers use numbers until project names are available. Layer 1 is bit 0.
The default mask includes every layer. An empty mask blocks all pairs.
Ctrl-click a cell to select only that layer. Ctrl-click it again to select
all other layers. Right-click for the property menu. The arrow beside
the label resets the property.

With the grid focused, use the arrow keys to move and Enter to activate.
Box handles adjust half-extents in metres. A change of 0.1 m adds 0.2 m
to the full width.

Each named collider, such as `Collider:pickup`, has its own layer and mask.
When handles are close together, the editor moves them apart. Drag along
the face normal to resize. The yellow line identifies the face.
