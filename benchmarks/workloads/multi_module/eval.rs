// Multi-module workload (module 2/3): stack/accumulator bytecode evaluator.

pub fn eval_program(ops: &[i64; 1024], args: &[i64; 1024], len: usize, init_acc: i64) -> i64 {
    let mut acc = init_acc;
    let mut reg: i64 = 17;
    let mut i: usize = 0;
    while i < len {
        let op = ops[i];
        let a = args[i];
        if op == 0 {
            acc = (acc + a * 3) & 2147483647;
        } else if op == 1 {
            acc = (acc ^ (a * 13 + reg)) & 2147483647;
        } else if op == 2 {
            reg = (reg + a + (acc & 63)) & 2147483647;
        } else {
            acc = ((acc + reg).wrapping_mul(5) + a) & 2147483647;
        }
        i += 1;
    }
    (acc ^ reg) & 2147483647
}
