mod analysis;
mod catalog;
pub mod snapshot;
mod wire;

pub use analysis::parser::worker as parser_worker;
pub use catalog::{connect, scan};
pub use wire::marshal_snapshot;

fn join<A: Send, B>(left: impl FnOnce() -> A + Send, right: impl FnOnce() -> B) -> (A, B) {
    std::thread::scope(|scope| {
        let task = scope.spawn(left);
        let result = right();
        (task.join().unwrap(), result)
    })
}

pub fn write_snapshot(
    writer: impl std::io::Write,
    data: &serde_json::Value,
) -> std::io::Result<()> {
    wire::write_snapshot(writer, data)
}
