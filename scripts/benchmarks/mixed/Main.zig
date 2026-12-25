fn fib(n: usize) usize {
    if (n < 2) return n;
    return fib(n - 1) + fib(n - 2);
}

pub fn main() u8 {
    var x = fib(30);
    if (x != 832040) return 1;
    var a: [65]usize = undefined;
    a[0] = 0;
    var total: u64 = 0;
    for (0..4000) |_| {
        for (1..a.len) |i| {
            x = (x * 251 + 17) % 65536;
            a[i] = x;
        }
        for (2..a.len) |i| {
            const value = a[i];
            var j = i;
            while (a[j - 1] > value) : (j -= 1) {
                a[j] = a[j - 1];
            }
            a[j] = value;
        }
        for (1..a.len) |i| total += i * a[i];
    }
    return @intFromBool(x != 41512 or total != 360774808576);
}
