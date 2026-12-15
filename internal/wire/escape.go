package wire

func displayByte(c byte) bool {
	return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '.' || c == '_'
}

// Display derives the informational suffix of a file name from a label: every byte outside
// [A-Za-z0-9._] becomes "_" and the first 32 bytes are kept. A label that is empty has no
// display. Readers never interpret it (PROTOCOL.md section 7.1).
func Display(label string) string {
	n := min(len(label), maxDisplay)
	b := make([]byte, n)
	for i := 0; i < n; i++ {
		if displayByte(label[i]) {
			b[i] = label[i]
		} else {
			b[i] = '_'
		}
	}
	return string(b)
}
