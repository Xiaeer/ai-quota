#[path = "../frontend_build.rs"]
mod frontend_build;

fn main() {
    frontend_build::prepare();
}
