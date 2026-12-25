module main

#include <stdio.h>

fn C.getchar() int

fn skip_space(first int) int {
	mut c := first
	for c == ` ` || c == `\t` || c == `\r` {
		c = C.getchar()
	}
	return c
}

fn invalid(first int) {
	mut c := first
	for c >= 0 && c != `\n` {
		c = C.getchar()
	}
	println('error: expected integer op integer')
}

fn calculate(first int) {
	mut c := first
	mut left := i64(0)
	mut value := i64(0)
	mut op := 0
	for part in 0 .. 2 {
		sign := if c == `-` { -1 } else { 1 }
		if c == `-` || c == `+` {
			c = C.getchar()
		}
		if c < `0` || c > `9` {
			invalid(c)
			return
		}
		value = 0
		for c >= `0` && c <= `9` {
			value = value * 10 + c - `0`
			if value > 999999999 {
				invalid(c)
				return
			}
			c = C.getchar()
		}
		value *= sign
		c = skip_space(c)
		if part == 0 {
			if c < 0 || c == `\n` {
				invalid(c)
				return
			}
			left = value
			op = c
			c = skip_space(C.getchar())
		}
	}
	if c >= 0 && c != `\n` {
		invalid(c)
		return
	}
	match rune(op) {
		`+` { println(left + value) }
		`-` { println(left - value) }
		`*` { println(left * value) }
		`/` {
			if value == 0 {
				println('error: division by zero')
			} else {
				println(left / value)
			}
		}
		else { invalid(c) }
	}
}

fn main() {
	mut c := skip_space(C.getchar())
	for c >= 0 {
		if c != `\n` {
			calculate(c)
			flush_stdout()
		}
		c = skip_space(C.getchar())
	}
}
