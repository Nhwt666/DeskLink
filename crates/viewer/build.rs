include!("../common/pe_rsrc.rs");

fn main() {
    emit_windows_resources(&AppResource {
        description: "DeskLink Viewer",
        product: "DeskLink",
        original_filename: "DeskLink-Viewer.exe",
        internal_name: "DeskLink Viewer",
        version: env!("CARGO_PKG_VERSION"),
    });
}
