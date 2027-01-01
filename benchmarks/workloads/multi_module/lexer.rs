// Multi-module workload (module 1/3): bytecode/expression stream generator & tokenizer.

pub fn build_program(ops: &mut [i64; 1024], args: &mut [i64; 1024], seed: i64) -> usize {
    let mut rng = seed;
    let mut i: usize = 0;
    while i < 1024 {
        rng = (rng.wrapping_mul(1103515245).wrapping_add(12345)) & 2147483647;
        let op = rng & 3;
        rng = (rng.wrapping_mul(1103515245).wrapping_add(12345)) & 2147483647;
        let arg = (rng & 255) + 1;
        ops[i] = op;
        args[i] = arg;
        i += 1;
    }
    1024
}
