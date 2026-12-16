"""Bobbin: the art pipeline's sample unit, a small round beetle-like creature.

A squat round shell on four stub legs, two big eyes at the front, two antennae with ball tips
and a short tail. One looping clip, `idle`: the shell bobs, the antennae sway, the tail wags.
Built from primitives with bmesh so it needs no add-on and runs in seconds.

Space: metres, Z up, standing on Z = 0, facing -Y (the engine's +Z after export).
"""
import math

import bmesh
import bpy
from mathutils import Matrix, Quaternion, Vector

FRAMES = 24          # the idle loop: frame 24 repeats frame 0

scene = bpy.context.scene
scene.render.fps = 30


def material(name, colour, stripes=None):
    """A material whose base colour is a small image, so the export carries a texture."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    size = 32
    image = bpy.data.images.new(name, size, size)
    pixels = []
    for y in range(size):
        for x in range(size):
            c = colour
            if stripes and (y // 4) % 2:
                c = stripes
            pixels.extend((c[0], c[1], c[2], 1.0))
    image.pixels = pixels
    image.pack()
    node = mat.node_tree.nodes.new("ShaderNodeTexImage")
    node.image = image
    shader = mat.node_tree.nodes["Principled BSDF"]
    mat.node_tree.links.new(shader.inputs["Base Color"], node.outputs["Color"])
    shader.inputs["Roughness"].default_value = 0.7
    return mat


SHELL = material("Shell", (0.55, 0.16, 0.08), stripes=(0.75, 0.42, 0.12))
SKIN = material("Skin", (0.22, 0.17, 0.14))
EYE = material("Eye", (0.92, 0.9, 0.78))
PUPIL = material("Pupil", (0.03, 0.03, 0.04))


def part(name, mat, build, transform):
    mesh = bpy.data.meshes.new(name)
    bm = bmesh.new()
    bm.loops.layers.uv.new("UVMap")      # the primitives fill it: the texture needs coordinates
    build(bm)
    bmesh.ops.transform(bm, matrix=transform, verts=bm.verts)
    bm.to_mesh(mesh)
    bm.free()
    for poly in mesh.polygons:
        poly.use_smooth = True
    mesh.materials.append(mat)
    obj = bpy.data.objects.new(name, mesh)
    scene.collection.objects.link(obj)
    return obj


def sphere(segments, rings, radius):
    return lambda bm: bmesh.ops.create_uvsphere(bm, u_segments=segments, v_segments=rings, radius=radius,
                                               calc_uvs=True)


def cone(segments, bottom, top, depth):
    return lambda bm: bmesh.ops.create_cone(bm, cap_ends=True, segments=segments, radius1=bottom,
                                           radius2=top, depth=depth, calc_uvs=True)


def at(x, y, z, scale=(1.0, 1.0, 1.0), turn=None):
    m = Matrix.Translation((x, y, z))
    if turn is not None:
        m = m @ turn.to_matrix().to_4x4()
    return m @ Matrix.Diagonal((*scale, 1.0))


# Each antenna rises from the shell behind the eyes, leaning forward and out; its bone runs
# from root to tip, so the ball at the tip moves with it.
ANTENNA = {}
for side, x in (("l", 1), ("r", -1)):
    root = Vector((0.07 * x, -0.12, 0.43))
    ANTENNA[side] = (root, root + Vector((0.25 * x, -0.35, 1.0)).normalized() * 0.2)

# ------------------------------------------------------------------ skeleton
arm = bpy.data.armatures.new("Bobbin")
rig = bpy.data.objects.new("Bobbin", arm)
scene.collection.objects.link(rig)
bpy.context.view_layer.objects.active = rig
bpy.ops.object.mode_set(mode="EDIT")
BONES = {
    "root": ((0, 0, 0), (0, 0, 0.1), None),
    "body": ((0, 0, 0.22), (0, 0, 0.42), "root"),
    "antenna_l": (*ANTENNA["l"], "body"),
    "antenna_r": (*ANTENNA["r"], "body"),
    "tail": ((0, 0.24, 0.24), (0, 0.38, 0.3), "body"),
}
for name, (head, tail, parent) in BONES.items():
    bone = arm.edit_bones.new(name)
    bone.head, bone.tail = head, tail
    if parent:
        bone.parent = arm.edit_bones[parent]
bpy.ops.object.mode_set(mode="OBJECT")


def bind(obj, bone):
    group = obj.vertex_groups.new(name=bone)
    group.add(range(len(obj.data.vertices)), 1.0, "REPLACE")
    modifier = obj.modifiers.new("Rig", "ARMATURE")
    modifier.object = rig


# ------------------------------------------------------------------ parts
bind(part("Shell", SHELL, sphere(20, 10, 0.25), at(0, 0.02, 0.27, (1.0, 1.15, 0.78))), "body")
bind(part("Belly", SKIN, sphere(16, 8, 0.2), at(0, 0.0, 0.18, (1.0, 1.1, 0.5))), "body")
for side, x in (("l", 1), ("r", -1)):
    bind(part("Eye_" + side, EYE, sphere(12, 8, 0.07), at(0.09 * x, -0.24, 0.36)), "body")
    bind(part("Pupil_" + side, PUPIL, sphere(8, 6, 0.032), at(0.1 * x, -0.295, 0.37)), "body")
    root, tip = ANTENNA[side]
    middle = (root + tip) / 2
    lean = (tip - root).to_track_quat("Z", "Y")
    bind(part("Antenna_" + side, SKIN, cone(6, 0.012, 0.008, 0.2), at(*middle, turn=lean)), "antenna_" + side)
    bind(part("AntennaTip_" + side, SHELL, sphere(8, 6, 0.028), at(*tip)), "antenna_" + side)
    for end, y in (("front", -0.12), ("back", 0.13)):
        bind(part("Leg_%s_%s" % (end, side), SKIN, cone(8, 0.05, 0.035, 0.16), at(0.17 * x, y, 0.08)), "root")
bind(part("Tail", SKIN, cone(8, 0.05, 0.01, 0.2),
          at(0, 0.33, 0.27, turn=Quaternion((1, 0, 0), math.radians(-70)))), "tail")

socket = bpy.data.objects.new("socket_head", None)
scene.collection.objects.link(socket)
socket.parent = rig
socket.parent_type = "BONE"
socket.parent_bone = "body"
socket.location = (0.0, 0.13, 0.0)     # from the body bone's tail, along it: just above the shell

# ------------------------------------------------------------------ the idle clip
action = bpy.data.actions.new("idle")
action.use_fake_user = True
rig.animation_data_create()
rig.animation_data.action = action
for frame in range(FRAMES + 1):
    phase = 2 * math.pi * frame / FRAMES
    poses = {
        "body": (Quaternion((0, 1, 0), math.radians(3) * math.sin(phase)), Vector((0, 0.025 * math.sin(phase), 0))),
        "antenna_l": (Quaternion((1, 0, 0), math.radians(14) * math.sin(phase + 0.8)), None),
        "antenna_r": (Quaternion((1, 0, 0), math.radians(14) * math.sin(phase + 1.6)), None),
        "tail": (Quaternion((0, 0, 1), math.radians(25) * math.sin(2 * phase)), None),
    }
    for name, (turn, move) in poses.items():
        bone = rig.pose.bones[name]
        bone.rotation_quaternion = turn
        bone.keyframe_insert("rotation_quaternion", frame=frame, group=name)
        if move is not None:
            bone.location = move
            bone.keyframe_insert("location", frame=frame, group=name)
low = action.pose_markers.new("bob_low")
low.frame = FRAMES * 3 // 4
rig.animation_data.action = None
for bone in rig.pose.bones:
    bone.rotation_quaternion = (1, 0, 0, 0)
    bone.location = (0, 0, 0)
