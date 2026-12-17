mod analysis;
mod catalog;
pub mod snapshot;
mod wire;

pub use analysis::parser::worker as parser_worker;
pub use catalog::{connect, scan};
pub use wire::marshal_snapshot;

pub fn write_snapshot(
    writer: impl std::io::Write,
    data: &serde_json::Value,
) -> std::io::Result<()> {
    wire::write_snapshot(writer, data)
}
