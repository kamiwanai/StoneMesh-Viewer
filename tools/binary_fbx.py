"""Run with Blender in background, factory startup, for a binary FBX fixture."""
import bpy
from pathlib import Path
out=Path(__file__).resolve().parents[1]/'fixtures'/'Blender'
out.mkdir(exist_ok=True)
bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.mesh.primitive_torus_add(major_segments=64,minor_segments=20)
ring=bpy.context.object
mat=bpy.data.materials.new('Check')
mat.use_nodes=True
nodes=mat.node_tree.nodes
tex=nodes.new('ShaderNodeTexImage')
tex.image=bpy.data.images.load(str(out.parent/'Bench'/'tiles 01.png'))
mat.node_tree.links.new(tex.outputs['Color'],nodes.get('Principled BSDF').inputs['Base Color'])
ring.data.materials.append(mat)
bpy.ops.mesh.primitive_cube_add(size=.7,location=(0,0,.65))
bpy.ops.export_scene.fbx(filepath=str(out/'Сборка 01.fbx'),path_mode='COPY', embed_textures=True,bake_anim=False)
