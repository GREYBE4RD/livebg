use libloading::Library;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub fn open(names: &[&str]) -> Result<Library> {
    for name in names {
        // Only load OS-provided shared libraries through the standard dynamic loader.
        if let Ok(lib) = unsafe { Library::new(name) } {
            return Ok(lib);
        }
    }
    Err(format!("Cannot load {}", names.join(" or ")).into())
}
pub unsafe fn sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    Ok(*lib.get::<T>(name)?)
}
