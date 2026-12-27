fn is_prime(n: i32) -> bool {
    let mut i = 2;
    while i * i <= n {
        if n % i == 0 {
            return false;
        }
        i += 1;
    }
    true
}

fn main() {
    let count = (2..=500000).filter(|&n| is_prime(n)).count();
    if count != 41538 {
        std::process::exit(1);
    }
}
