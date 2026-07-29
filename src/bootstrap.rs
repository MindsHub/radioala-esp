use crate::prelude::imports::*;

#[panic_handler]
pub fn panic(info: &PanicInfo) -> ! {
    const WAIT_CYCLES: u32 = 240000000;
    defmt::println!("!!! PANIC: {}", info);
    let start = get_cycle_count();
    while get_cycle_count().wrapping_sub(start) < WAIT_CYCLES {}
    software_reset();
}
