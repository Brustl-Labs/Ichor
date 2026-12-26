struct Node {
    key: i64,
    val: i64,
    tag: i64,
}

fn update_node(n: &mut Node, step: i64) {
    n.key = (n.key.wrapping_add(step.wrapping_mul(3))) & 2147483647;
    n.val = (n.val ^ (step.wrapping_mul(7).wrapping_add(13))) & 2147483647;
    n.tag = (n.tag + 1) & 1023;
}

fn main() {
    let mut acc: i64 = 0;
    let mut i: i64 = 0;
    while i < 3000000 {
        let mut b = Box::new(Node {
            key: i,
            val: acc & 65535,
            tag: i & 255,
        });
        update_node(&mut b, i);
        acc = (acc + b.key + b.val + b.tag) & 2147483647;
        i += 1;
    }
    println!("{}", acc);
}
