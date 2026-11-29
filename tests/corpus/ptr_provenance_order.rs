// corpus: pointer address arithmetic and fat-pointer ordering — a
// packed field address is its base plus the packed layout offset, a
// subslice address is the base plus the element offset, and raw fat
// pointers order by address first and metadata (length) second.
#[repr(packed)]
struct Misaligner {
    _head: u8,
    tail: u64,
}

fn main() {
    let memory = [Misaligner { _head: 0, tail: 7 }, Misaligner { _head: 0, tail: 9 }];
    let base = std::ptr::addr_of!(memory[0]) as usize;
    let tail = std::ptr::addr_of!(memory[0].tail) as usize;
    let second = std::ptr::addr_of!(memory[1]) as usize;
    let tail_value = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(memory[1].tail)) };

    let array = [0u8, 1, 2, 3, 4];
    let p0 = &array[0..0] as *const [u8];
    let p1 = &array[0..1] as *const [u8];
    let p5 = &array as *const [u8];
    let p_next = &array[1..] as *const [u8];
    let ordered = p0 < p1 && p1 < p5 && p5 < p_next && p0 == &array[0..0] as *const [u8];
    let sub_diff = (p_next as *const u8 as usize) - (p5 as *const u8 as usize);
    println!("{} {} {} {} {}", tail - base, second - base, tail_value, ordered, sub_diff);
}
