//! The `emptyhand` binary.

#[global_allocator]
static ALLOC: emptyhand_alloc::Alloc = emptyhand_alloc::Alloc;

fn main() {
    std::process::exit(emptyhand_cli::run());
}
