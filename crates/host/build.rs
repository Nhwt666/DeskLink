include!("../common/pe_rsrc.rs");

fn main() {
    emit_windows_resources(&AppResource {
        description: "DeskLink",
        product: "DeskLink",
        original_filename: "DeskLink-Host.exe",
        internal_name: "DeskLink",
        version: env!("CARGO_PKG_VERSION"),
    });
}
