
use crate::prelude::imports::*;

#[panic_handler]
pub fn panic(info: &PanicInfo) -> ! {
    const WAIT_CYCLES: u32 = 240000000;
    println!("!!! PANIC: {}", info);
    /*embassy_futures::block_on(async {
        Timer::after(Duration::from_millis(1000)).await;
    });*/
    let start = get_cycle_count();
    while get_cycle_count().wrapping_sub(start) < WAIT_CYCLES {}
    software_reset();
}
