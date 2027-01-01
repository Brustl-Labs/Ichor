// Multi-module workload (module 3/3): driver combining lexer and eval modules.
mod lexer;
mod eval;

use lexer::build_program;
use eval::eval_program;

fn main() {
    let mut ops = [0i64; 1024];
    let mut args = [0i64; 1024];

    let mut acc: i64 = 42;
    let mut round: i64 = 0;
    while round < 1800 {
        let len = build_program(&mut ops, &mut args, (round * 97 + acc) & 2147483647);
        acc = eval_program(&ops, &args, len, acc);
        round += 1;
    }
    println!("{}", acc);
}
