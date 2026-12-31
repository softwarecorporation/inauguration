function fib(n) {
  return n < 2 ? n : fib(n - 1) + fib(n - 2);
}

let x = fib(30);
if (x !== 832040) process.exit(1);
const a = new Int32Array(65);
let total = 0;
for (let batch = 0; batch < 4000; batch++) {
  for (let i = 1; i <= 64; i++) {
    x = (x * 251 + 17) % 65536;
    a[i] = x;
  }
  for (let i = 2; i <= 64; i++) {
    const value = a[i];
    let j = i;
    while (a[j - 1] > value) {
      a[j] = a[j - 1];
      j--;
    }
    a[j] = value;
  }
  for (let i = 1; i <= 64; i++) total += i * a[i];
}
if (x !== 41512 || total !== 360774808576) process.exit(1);
