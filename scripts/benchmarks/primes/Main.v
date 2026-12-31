fn is_prime(n int) bool {
	for i := 2; i * i <= n; i++ {
		if n % i == 0 {
			return false
		}
	}
	return true
}

fn main() {
	mut count := 0
	for n in 2 .. 500001 {
		if is_prime(n) {
			count++
		}
	}
	if count != 41538 {
		exit(1)
	}
}
