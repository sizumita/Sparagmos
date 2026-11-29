// corpus: zero-sized pointer addresses — a reference to a zero-sized
// temporary is the dangling address of the type alignment, constant
// offsets from it are arithmetic, empty allocations share the
// dangling address of their element alignment, and a named static
// still owns a unique address distinct from that dangling address.
#[repr(align(4))]
struct Foo;

static FOO: Foo = Foo;

const A: *const () = (&() as *const ()).wrapping_byte_add(2);
const B: *const () = (&Foo as *const _ as *const ()).wrapping_byte_add(usize::MAX);
const C: *const () = (&Foo as *const _ as *const ()).wrapping_byte_add(2);

fn main() {
    let unit_addr = &() as *const () as usize;
    let foo_addr = &Foo as *const Foo as usize;
    let static_stable = (&FOO as *const Foo) == (&FOO as *const Foo);
    let static_not_dangling = (&FOO as *const Foo as usize) != 4;
    let empty_vec = Vec::<i32>::new().as_ptr();
    let empty_slice = <&[i32]>::default().as_ptr();
    let empty_box = Box::<[i32]>::default().as_ptr();
    let empty_lit = (&[] as &[i32]).as_ptr();
    println!(
        "{} {} {} {} {} {} {} {}",
        unit_addr,
        foo_addr,
        A.addr(),
        B.addr(),
        C.addr(),
        static_stable,
        static_not_dangling,
        empty_vec == empty_slice && empty_box == empty_lit && empty_vec == empty_lit
    );
}
