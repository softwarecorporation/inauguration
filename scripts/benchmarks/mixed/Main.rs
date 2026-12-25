fn fib(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    fib(n - 1) + fib(n - 2)
}

fn main() {
    let mut x = fib(30);
    if x != 832040 {
        std::process::exit(1);
    }
    let mut a = [0; 65];
    let mut total = 0;
    for _ in 0..4000 {
        for item in &mut a[1..] {
            x = (x * 251 + 17) % 65536;
            *item = x;
        }
        for i in 2..a.len() {
            let value = a[i];
            let mut j = i;
            while a[j - 1] > value {
                a[j] = a[j - 1];
                j -= 1;
            }
            a[j] = value;
        }
        for (i, value) in a.iter().enumerate().skip(1) {
            total += i as u64 * value;
        }
    }
    if x != 41512 || total != 360774808576 {
        std::process::exit(1);
    }
}
