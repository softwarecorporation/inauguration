package main

import "os"

func isPrime(n int) bool {
	for i := 2; i*i <= n; i++ {
		if n%i == 0 {
			return false
		}
	}
	return true
}

func main() {
	count := 0
	for n := 2; n <= 500000; n++ {
		if isPrime(n) {
			count++
		}
	}
	if count != 41538 {
		os.Exit(1)
	}
}
