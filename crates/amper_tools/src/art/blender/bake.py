"""Bake an opaque atlas in the disposable export scene, before lower LODs."""
import math
import struct
import zlib

import bpy
import numpy as np

import amper_art


def png(rgb, alpha):
    """Encode straight sRGB and independent linear coverage without premultiplying."""
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    n = len(rgb)
    rgb = np.clip(rgb, 0, 1)
    rows = np.zeros((n, 1 + 4 * n), dtype=np.uint8)
    pixels = rows[:, 1:].reshape(n, n, 4)
    pixels[:, :, :3] = np.rint(255 * np.where(rgb <= .0031308, 12.92 * rgb,
                                              1.055 * rgb ** (1 / 2.4) - .055))
    pixels[:, :, 3] = np.rint(alpha * 255)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows[::-1].tobytes())) + chunk(b"IEND", b""))


def copy_input(tree, dest, source):
    if source.is_linked:
        tree.links.new(source.links[0].from_socket, dest)
    else:
        dest.default_value = source.default_value


def prepare(mat, image):
    if not mat.use_nodes:
        colour = mat.diffuse_color[:]
        mat.use_nodes = True
        mat.node_tree.nodes.get("Principled BSDF").inputs["Base Color"].default_value = colour
    tree = mat.node_tree
    output = tree.get_output_node("CYCLES")
    links = output.inputs["Surface"].links if output else []
    shader = links[0].from_node if links else None
    # Evaluate colour through emission, preserving the original surface for
    # the actual emission pass (including any shader mix weights).
    surface = output.inputs["Surface"] if output else None
    def colour_node(node):
        if node.type == "MIX_SHADER":
            mix = tree.nodes.new("ShaderNodeMixShader")
            copy_input(tree, mix.inputs[0], node.inputs[0])
            for slot in (1, 2):
                if node.inputs[slot].is_linked:
                    child = node.inputs[slot].links[0].from_node
                    tree.links.new(colour_node(child), mix.inputs[slot])
            return mix.outputs[0]
        emit = tree.nodes.new("ShaderNodeEmission")
        if node.type == "BSDF_PRINCIPLED":
            copy_input(tree, emit.inputs["Color"], node.inputs["Base Color"])
        elif node.type == "BSDF_DIFFUSE":
            copy_input(tree, emit.inputs["Color"], node.inputs["Color"])
        elif node.type == "EMISSION":
            emit.inputs["Strength"].default_value = 0
        else:
            amper_art.fail("export", mat.name + ": unsupported bake shader " + node.type)
        return emit.outputs[0]

    if not shader:
        amper_art.fail("export", mat.name + ": no material surface")
    original = links[0].from_socket
    tree.links.new(colour_node(shader), surface)
    target = tree.nodes.new("ShaderNodeTexImage")
    target.image = image
    tree.nodes.active = target
    return tree, surface, original


def bake(parts, options, select):
    n = options["size"]
    material, group = options.get("team_material"), options.get("team_group")
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.samples = 1
    scene.cycles.use_denoising = False
    image = bpy.data.images.new("Atlas", n, n, float_buffer=True, is_data=True)
    materials = {}
    uv = "AmperAtlas"
    for obj in parts:
        mesh = obj.data
        if mesh.users > 1:
            obj.data = mesh = mesh.copy()
        if not obj.material_slots or any(not slot.material for slot in obj.material_slots):
            amper_art.fail("export", obj.name + ": bake needs every material slot filled")
        for slot in obj.material_slots:
            mat = slot.material
            if mat not in materials:
                materials[mat] = prepare(mat, image)
        if mesh.uv_layers.get(uv) or len(mesh.uv_layers) >= 8:
            amper_art.fail("export", obj.name + ": reserve a free UV layer named " + uv)
        mesh.uv_layers.active = mesh.uv_layers.new(name=uv)
    select(parts, parts[0])
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(angle_limit=math.radians(75), island_margin=0.002)
    bpy.ops.uv.select_all(action="SELECT")
    bpy.ops.uv.average_islands_scale()
    bpy.ops.uv.pack_islands(shape_method="AABB", margin=0.003)
    bpy.ops.object.mode_set(mode="OBJECT")

    def render():
        result = bpy.ops.object.bake(type="EMIT", uv_layer=uv, margin=max(1, min(4, n // 256)),
                                     use_clear=True, use_selected_to_active=False)
        if "FINISHED" not in result:
            amper_art.fail("export", "Cycles could not bake the atlas")
        pixels = np.empty(n * n * 4, dtype=np.float32)
        image.pixels.foreach_get(pixels)
        return pixels.reshape(n, n, 4)[:, :, :3]

    base = render()
    for tree, surface, original in materials.values():
        tree.links.new(original, surface)
    glow = render()
    alpha = mask_alpha = 1.
    suffix = ""
    if group or material:
        for mat, (tree, surface, _) in materials.items():
            node = tree.nodes.new("ShaderNodeEmission")
            tree.links.new(node.outputs[0], surface)
            emit = node.inputs
            if group:
                node = tree.nodes.new("ShaderNodeAttribute")
                node.attribute_name = group
                tree.links.new(node.outputs["Fac"], emit["Color"])
            else:
                emit["Color"].default_value = (float(mat.name == material),) * 3 + (1.,)
        team = render()[:, :, 0].clip(0, 1)
        if not team.any():
            amper_art.fail("export", "no baked team coverage for " + (group or material))
        for layer in (base, glow):
            grey = layer @ np.array([.2126, .7152, .0722], dtype=np.float32)
            layer += team[:, :, None] * (grey[:, :, None] - layer)
        # Reserve bytes 128..255 so zero and full coverage decode exactly.
        coverage = (128. + 127. * team) / 255.
        if options.get("team_channel") == "mask_alpha":
            mask_alpha = coverage
            suffix = "#team_mask_alpha"
        else:
            alpha = coverage
            suffix = "#team_alpha"
    single = bpy.data.materials.new("Atlas")
    for obj in parts:
        mesh = obj.data
        for layer in list(mesh.uv_layers)[::-1]:
            if layer.name != uv:
                mesh.uv_layers.remove(layer)
        mesh.materials.clear()
        mesh.materials.append(single)
    strength = max(1., float(glow.max()))
    return png(base, alpha), png(glow / strength, mask_alpha), strength, suffix
