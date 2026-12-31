#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

func fib(_ n: Int) -> Int {
    n < 2 ? n : fib(n - 1) + fib(n - 2)
}

var x = fib(30)
if x != 832040 { exit(1) }
var a = Array(repeating: 0, count: 65)
var total = 0
for _ in 0..<4000 {
    for i in 1...64 {
        x = (x * 251 + 17) % 65536
        a[i] = x
    }
    for i in 2...64 {
        let value = a[i]
        var j = i
        while a[j - 1] > value {
            a[j] = a[j - 1]
            j -= 1
        }
        a[j] = value
    }
    for i in 1...64 { total += i * a[i] }
}
if x != 41512 || total != 360774808576 { exit(1) }
