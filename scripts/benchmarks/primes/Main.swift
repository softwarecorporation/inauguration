#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

func isPrime(_ n: Int) -> Bool {
    var i = 2
    while i * i <= n {
        if n % i == 0 { return false }
        i += 1
    }
    return true
}

var count = 0
for n in 2...500000 where isPrime(n) {
    count += 1
}
if count != 41538 { exit(1) }
