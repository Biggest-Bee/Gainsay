// quick fuzz: random byte-ish strings through parse, assert no panic
fn main() {
    let mut seed: u64 = 0x12345;
    let mut rng = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let pieces = [
        "MATCH", "(", ")", "[", "]", "{", "}", ":", ",", "RETURN", "WHERE", "n", "a", "1", "1.5",
        "'x'", "\"y\"", "-", ">", "<", "=", "*", "..", "`", "\\", "\n", " ", "true", "null", "AND",
        "OR", "NOT", "IN", "IS", "NULL", "COUNT", "DISTINCT", "ORDER", "BY", "LIMIT", "SKIP",
        "WITH", "UNWIND", "AS", "CASE", "WHEN", "THEN", "ELSE", "END", "XOR", "STARTS", "WITH",
        "ENDS", "CONTAINS", "=~", "^", "$", "?", ".", "+", "/", "%", "|", "..", "->", "<-", "--",
    ];
    for i in 0..200_000u64 {
        let mut q = String::new();
        let n = (rng() % 12 + 1) as usize;
        for _ in 0..n {
            q.push_str(pieces[(rng() as usize) % pieces.len()]);
            q.push(' ');
        }
        let r = std::panic::catch_unwind(|| gainsay_parse::parse(&q));
        if r.is_err() {
            println!("PANIC on iter {i}: {q:?}");
            std::process::exit(1);
        }
        if i % 50000 == 0 {
            eprintln!("{i} ok");
        }
    }
    println!("no panics in 200k iterations");
}
