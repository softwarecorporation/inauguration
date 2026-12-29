unsafe extern "C" {
    fn getchar() -> i32;
    fn write(fd: i32, bytes: &[i64; 1], count: usize) -> isize;
}

fn recurrence(mut x: i64) -> i64 {
    let mut i = 0i64;
    while i < 6000003 {
        x = (x * 48271 + i) % 2147483647;
        i += 1;
    }
    x
}

fn is_prime(n: i64) -> bool {
    let mut d = 2i64;
    while d * d <= n {
        if n % d == 0 {
            return false;
        }
        d += 1;
    }
    true
}

fn count_primes(limit: i64) -> i64 {
    let mut n = 2i64;
    let mut count = 0i64;
    while n <= limit {
        if is_prime(n) {
            count += 1;
        }
        n += 1;
    }
    count
}

fn main() {
    let mode = unsafe { getchar() };
    let seed = unsafe { getchar() } as i64;
    let answer = if mode == 0 {
        recurrence(seed)
    } else {
        count_primes(400000 + seed * 997)
    };
    let result = [answer];
    unsafe {
        write(1, &result, 8);
    }
}
