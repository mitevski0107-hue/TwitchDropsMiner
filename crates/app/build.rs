// Gives tdm.exe its icon. The Windows resource is prebuilt from assets/icon.rc
// (windres), so building needs no resource compiler and works from paths
// with spaces. To change the icon: replace assets/icon.ico, then run
//   windres -i icon.rc -O coff -o icon-gnu.o   and   windres -i icon.rc -O res -o icon-msvc.res
// from a folder without spaces, and copy the two outputs into assets/.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon-gnu.o");
    println!("cargo:rerun-if-changed=assets/icon-msvc.res");
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let file = if target.contains("msvc") {
        "icon-msvc.res"
    } else {
        "icon-gnu.o"
    };
    println!("cargo:rustc-link-arg-bins={dir}/assets/{file}");
}
