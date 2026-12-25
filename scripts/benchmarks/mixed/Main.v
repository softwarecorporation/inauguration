fn fib(n int) int {
	if n < 2 {
		return n
	}
	return fib(n - 1) + fib(n - 2)
}

fn main() {
	mut x := fib(30)
	if x != 832040 {
		exit(1)
	}
	mut a := [65]int{}
	mut total := i64(0)
	for _ in 0 .. 4000 {
		for i in 1 .. 65 {
			x = (x * 251 + 17) % 65536
			a[i] = x
		}
		for i in 2 .. 65 {
			value := a[i]
			mut j := i
			for a[j - 1] > value {
				a[j] = a[j - 1]
				j--
			}
			a[j] = value
		}
		for i in 1 .. 65 {
			total += i64(i) * a[i]
		}
	}
	if x != 41512 || total != 360774808576 {
		exit(1)
	}
}
