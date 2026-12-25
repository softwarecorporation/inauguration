struct Span {
    let start: Int64
    let end: Int64

    func length() -> Int64 {
        end - start
    }

    func scaled(by factor: Int64) -> Int64 {
        return self.length() * factor
    }
}

@_cdecl("space_span")
public func spaceSpan(_ lower: Int64, _ upper: Int64, _ scale: Int64) -> Int64 {
    let span = Span(start: lower, end: upper)
    return span.scaled(by: scale)
}
