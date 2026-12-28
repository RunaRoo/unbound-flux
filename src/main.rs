// Counts heap use for the memory reports; the library itself never sets an allocator.
#[global_allocator]
static GLOBAL: unbound_flux::diagnostics::heap::CountingAlloc = unbound_flux::diagnostics::heap::CountingAlloc;

fn main() {
    unbound_flux::cli_main()
}
