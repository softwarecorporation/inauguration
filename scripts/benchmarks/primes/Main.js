function isPrime(n) {
  for (let i = 2; i * i <= n; i++) {
    if (n % i === 0) return false;
  }
  return true;
}

let count = 0;
for (let n = 2; n <= 500000; n++) {
  if (isPrime(n)) count++;
}
if (count !== 41538) process.exit(1);
