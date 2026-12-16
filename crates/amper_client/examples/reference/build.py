"""Blender 5.3. Run from repository root with -b -t 2 -P path/to/build.py."""
from math import sin, cos, pi, tau
from pathlib import Path
from struct import pack
import bpy
from mathutils import Vector

root = Path(__file__).parent
bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene


def grid(name, width, height, point, location, color, smooth=True):
    points, faces, uvs = [], [], []
    for j in range(height+1):
        for i in range(width+1):
            u, v = i/width, j/height
            x, y, z = point(u, v)
            points.append((x, -z, y))
            uvs.append((u, v))
            k = len(points)-1
            if i and j:
                faces.append((k-width-2, k-width-1, k, k-1))
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata(points, [], faces)
    mesh.update()
    uv = mesh.uv_layers.new()
    for loop in mesh.loops:
        uv.data[loop.index].uv = uvs[loop.vertex_index]
    for face in mesh.polygons:
        face.use_smooth = smooth
    mesh.calc_tangents()
    mesh.calc_loop_triangles()
    obj = bpy.data.objects.new(name, mesh)
    scene.collection.objects.link(obj)
    obj.location = location
    mat = bpy.data.materials.new(name)
    mat.diffuse_color = (*color, 1)
    mat.use_nodes = True
    mat.node_tree.nodes['Principled BSDF'].inputs['Base Color'].default_value = (*color, 1)
    mesh.materials.append(mat)
    # Deduplicate corners after Blender splits hard edges and computes tangents.
    vertices, indices = {}, []
    for tri in mesh.loop_triangles:
        for corner in tri.loops:
            loop = mesh.loops[corner]
            p = mesh.vertices[loop.vertex_index].co
            def axes(a):
                return a.x, a.z, -a.y
            normal, tangent = loop.normal, loop.tangent
            if name == 'orb':
                normal = p.normalized()
                a = tau*uvs[loop.vertex_index][0]
                tangent = Vector((cos(a), sin(a), 0))
            key = pack('<12f', *axes(p), *axes(normal), *axes(tangent),
                       loop.bitangent_sign, *uvs[loop.vertex_index])
            indices.append(vertices.setdefault(key, len(vertices)))
    assert len(vertices) < 65536 and len(indices) < 30000
    (root/(name+'.mesh')).write_bytes(pack('<I', len(vertices))+b''.join(vertices)
                                      +pack(f'<{len(indices)}H', *indices))


def orb(u, v):
    a, b = tau*u, (v-.5)*pi
    return cos(b)*sin(a), sin(b), cos(b)*cos(a)


def fold(u, v):
    a = (u*3+.1*v+.055*sin(u*tau+3*v))*tau
    return u-.5, v-.5-.054*(1-v)*sin(u*pi)-.028*sin(a), (.09-.045*v)*sin(a)+.02*cos(a*2)


def arch(u, v):
    r, z = [(1, .13), (1.15, .13), (1.15, -.13), (1, -.13), (1, .13)][round(4*u)]
    return r*cos(pi*v), r*sin(pi*v), z


def pine(u, v):
    k = round(v*13)
    level = k//2
    a = tau*u
    r = (1-.146*level)*(.95 if k%2 == 0 else .36)*(.94+.09*cos(7*a+level)+.16*sin(11*a))
    y = .35+level*.52+.47*(k%2)+.13*cos(7*a+level)*r
    return r*sin(a)+.024*y, y, r*cos(a)


def rock(u, v):
    x, y, z = orb(u, v)
    r = 1+.17*sin(4*x+3*y)*cos(4*z)+.08*cos(7*y+2*z)
    return x*r, .68*y*r+.15, z*r*.84


grid('orb', 48, 28, orb, (-1.25, 0, 1), (.61, .045, .024))
grid('silk', 52, 16, fold, (.58, 0, 1.58), (.05, .26, .49))
grid('arch', 4, 96, arch, (-1, 1, 2.15), (.82, .5, .2), False)
grid('fir', 36, 13, pine, (2, 1, 0), (.054, .18, .12), False)
grid('distant', 8, 13, pine, (0,0,0), (.054, .18, .12), False)
scene.objects['distant'].hide_render = True
grid('basalt', 11, 7, rock, (.25, -.5, .1), (.23, .28, .31), False)
bpy.ops.object.camera_add(location=(3, -11, 4))
scene.camera = bpy.context.object
scene.camera.rotation_euler = (Vector((0, 0, 1.75))-scene.camera.location).to_track_quat('-Z','Y').to_euler()
scene.camera.data.type = 'ORTHO'
scene.camera.data.ortho_scale = 9.4
scene.render.engine = 'CYCLES'
scene.cycles.samples = 12
scene.cycles.use_denoising = False
scene.world = bpy.data.worlds.new('Studio')
scene.world.color = (.36,.42,.52)
bpy.ops.object.light_add(type='AREA', location=(-3,-4,6))
bpy.context.object.data.energy = 950
bpy.context.object.data.size = 4
scene.render.resolution_x, scene.render.resolution_y = 960, 540
scene.render.filepath = str(Path.cwd()/'.scratch/forms.png')
bpy.ops.render.render(write_still=True)
