package main

import "os"

func fib(n int) int {
	if n < 2 {
		return n
	}
	return fib(n-1) + fib(n-2)
}

func main() {
	x := fib(30)
	if x != 832040 {
		os.Exit(1)
	}
	var a [65]int
	var total int64
	for batch := 0; batch < 4000; batch++ {
		for i := 1; i <= 64; i++ {
			x = (x*251 + 17) % 65536
			a[i] = x
		}
		for i := 2; i <= 64; i++ {
			value, j := a[i], i
			for a[j-1] > value {
				a[j] = a[j-1]
				j--
			}
			a[j] = value
		}
		for i := 1; i <= 64; i++ {
			total += int64(i * a[i])
		}
	}
	if x != 41512 || total != 360774808576 {
		os.Exit(1)
	}
}
