use std::{path::{Path,PathBuf},io::Read};
pub const MAX_VERTICES: usize = 12_000_000;
#[repr(C)]
#[derive(Debug,Clone,Copy,Default)]
pub struct Vertex {pub pos:[f32;3],pub uv:[f32;2]}
#[derive(Debug,Default)]
pub struct Part {pub vertices:Vec<Vertex>,pub color:[f32;3],pub texture:Option<usize>}
#[derive(Debug)]
pub enum Image {File(PathBuf),Bytes(Vec<u8>)}
#[derive(Debug,Default)]
pub struct Model {pub parts:Vec<Part>,pub images:Vec<Image>,pub faces:usize,pub quads:Option<usize>,pub triangles:usize}

pub fn resource(parent:&Path,name:&str)->Option<PathBuf>{
    let s=name.trim();
    if s.starts_with(['/', '\\']) || s.contains([':', '\0'])||s.is_empty(){return None}
    Some(parent.join(s))
}
pub fn read(path:&Path,limit:usize)->Result<Vec<u8>,String>{
    let mut f=std::fs::File::open(path).map_err(|e|e.to_string())?;
    if f.metadata().map_err(|e|e.to_string())?.len()>limit as u64{return Err("Слишком большой файл".into())}
    let mut v=Vec::new();
    (&mut f).take(limit as u64+1).read_to_end(&mut v).map_err(|e|e.to_string())?;
    if v.len()>limit{return Err("Слишком большой файл".into())}
    Ok(v)
}
