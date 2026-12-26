struct Vec4096 {
    len: i64,
    data: [f64; 4096],
}

fn init_arrays(a: &mut [f64; 4096], b: &mut [f64; 4096]) {
    let mut i = 0;
    while i < 4096 {
        a[i] = ((i & 7) + 1) as f64 * 0.25;
        b[i] = ((i & 3) + 1) as f64 * 0.5;
        i += 1;
    }
}

#[inline(never)]
fn fma_accum(a: &[f64; 4096], b: &[f64; 4096], out: &mut [f64; 4096], scale: f64) {
    let mut i = 0;
    while i < 4096 {
        out[i] = out[i] + a[i] * b[i] * scale;
        i += 1;
    }
}

#[inline(never)]
fn dot_reduce(a: &[f64; 4096], b: &[f64; 4096]) -> f64 {
    let mut acc = 0.0;
    let mut i = 0;
    while i < 4096 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    acc
}

fn main() {
    let mut va = Vec4096 { len: 4096, data: [0.0; 4096] };
    let mut vb = Vec4096 { len: 4096, data: [0.0; 4096] };
    let mut vc = Vec4096 { len: 4096, data: [0.0; 4096] };
    init_arrays(&mut va.data, &mut vb.data);

    let mut step = 0;
    while step < 20000 {
        fma_accum(&va.data, &vb.data, &mut vc.data, 0.125);
        step += 1;
    }

    let total = dot_reduce(&va.data, &vc.data);
    println!("{}", total as i64 + (va.len - vb.len));
}
