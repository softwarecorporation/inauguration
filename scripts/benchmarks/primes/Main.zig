fn isPrime(n: usize) bool {
    var i: usize = 2;
    while (i * i <= n) : (i += 1) {
        if (n % i == 0) return false;
    }
    return true;
}

pub fn main() u8 {
    var count: usize = 0;
    for (2..500001) |n| {
        if (isPrime(n)) count += 1;
    }
    return @intFromBool(count != 41538);
}
