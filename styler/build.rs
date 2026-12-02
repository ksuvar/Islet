// rustc exports DllCanUnloadNow and DllGetClassObject without the PRIVATE flag a .def file would give them, so
// link.exe warns LNK4104. The exports work either way; COM loads them with GetProcAddress, not an import lib.
fn main() {
    println!("cargo:rustc-link-arg-cdylib=/IGNORE:4104");
}
