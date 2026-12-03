//! Go's text/tabwriter, which laid out spirelens-db's tables: the same cells, padding and
//! flush points, so the tables print as they did.

pub const ALIGN_RIGHT: u32 = 1 << 2;
const ESCAPE: u8 = 0xff;

#[derive(Clone, Copy, Default)]
struct Cell {
    size: usize,
    width: usize,
    htab: bool,
}

/// `tabwriter.NewWriter(w, minwidth, tabwidth, padding, padchar, flags)`, collecting what it
/// writes in `out`.
pub struct TabWriter {
    pub out: Vec<u8>,
    minwidth: usize,
    tabwidth: usize,
    padding: usize,
    padchar: u8,
    flags: u32,
    buf: Vec<u8>,
    pos: usize,
    cell: Cell,
    end_char: u8,
    lines: Vec<Vec<Cell>>,
    widths: Vec<usize>,
}

fn rune_count(b: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < b.len() {
        let (_, size) = crate::gojson::decode_rune(&b[i..]);
        i += size.max(1);
        n += 1;
    }
    n
}

impl TabWriter {
    pub fn new(
        minwidth: usize,
        tabwidth: usize,
        padding: usize,
        padchar: u8,
        mut flags: u32,
    ) -> TabWriter {
        if padchar == b'\t' {
            flags &= !ALIGN_RIGHT;
        }
        let mut t = TabWriter {
            out: Vec::new(),
            minwidth,
            tabwidth,
            padding,
            padchar,
            flags,
            buf: Vec::new(),
            pos: 0,
            cell: Cell::default(),
            end_char: 0,
            lines: Vec::new(),
            widths: Vec::new(),
        };
        t.reset();
        t
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.pos = 0;
        self.cell = Cell::default();
        self.end_char = 0;
        self.lines.clear();
        self.widths.clear();
        self.lines.push(Vec::new());
    }

    fn write_padding(&mut self, textw: usize, cellw: usize, use_tabs: bool) {
        if self.padchar == b'\t' || use_tabs {
            if self.tabwidth == 0 {
                return;
            }
            let cellw = cellw.div_ceil(self.tabwidth) * self.tabwidth;
            let n = cellw - textw;
            for _ in 0..n.div_ceil(self.tabwidth) {
                self.out.push(b'\t');
            }
            return;
        }
        for _ in 0..cellw.saturating_sub(textw) {
            self.out.push(self.padchar);
        }
    }

    fn write_lines(&mut self, pos0: usize, line0: usize, line1: usize) -> usize {
        let mut pos = pos0;
        for i in line0..line1 {
            let line = self.lines[i].clone();
            for (j, c) in line.iter().enumerate() {
                if c.size == 0 {
                    if j < self.widths.len() {
                        self.write_padding(c.width, self.widths[j], false);
                    }
                } else if self.flags & ALIGN_RIGHT == 0 {
                    let text = self.buf[pos..pos + c.size].to_vec();
                    self.out.extend_from_slice(&text);
                    pos += c.size;
                    if j < self.widths.len() {
                        self.write_padding(c.width, self.widths[j], false);
                    }
                } else {
                    if j < self.widths.len() {
                        self.write_padding(c.width, self.widths[j], false);
                    }
                    let text = self.buf[pos..pos + c.size].to_vec();
                    self.out.extend_from_slice(&text);
                    pos += c.size;
                }
            }
            if i + 1 == self.lines.len() {
                let text = self.buf[pos..pos + self.cell.size].to_vec();
                self.out.extend_from_slice(&text);
                pos += self.cell.size;
            } else {
                self.out.push(b'\n');
            }
        }
        pos
    }

    fn format(&mut self, pos0: usize, line0: usize, line1: usize) -> usize {
        let mut pos = pos0;
        let mut line0 = line0;
        let column = self.widths.len();
        let mut this = line0;
        while this < line1 {
            if column + 1 >= self.lines[this].len() {
                this += 1;
                continue;
            }
            pos = self.write_lines(pos, line0, this);
            line0 = this;
            let mut width = self.minwidth;
            while this < line1 {
                let line = &self.lines[this];
                if column + 1 >= line.len() {
                    break;
                }
                let c = line[column];
                if c.width + self.padding > width {
                    width = c.width + self.padding;
                }
                this += 1;
            }
            self.widths.push(width);
            pos = self.format(pos, line0, this);
            self.widths.pop();
            line0 = this;
        }
        self.write_lines(pos, line0, line1)
    }

    fn append(&mut self, text: &[u8]) {
        self.buf.extend_from_slice(text);
        self.cell.size += text.len();
    }

    fn update_width(&mut self) {
        self.cell.width += rune_count(&self.buf[self.pos..]);
        self.pos = self.buf.len();
    }

    fn end_escape(&mut self) {
        if self.end_char == ESCAPE {
            self.update_width();
            self.cell.width -= 2;
        }
        self.pos = self.buf.len();
        self.end_char = 0;
    }

    fn terminate_cell(&mut self, htab: bool) -> usize {
        self.cell.htab = htab;
        let c = self.cell;
        let line = self.lines.last_mut().unwrap();
        line.push(c);
        self.cell = Cell::default();
        line.len()
    }

    fn flush_no_defers(&mut self) {
        if self.cell.size > 0 {
            if self.end_char != 0 {
                self.end_escape();
            }
            self.terminate_cell(false);
        }
        let n = self.lines.len();
        self.format(0, 0, n);
        self.reset();
    }

    pub fn flush(&mut self) {
        self.flush_no_defers();
    }

    pub fn write(&mut self, buf: &[u8]) {
        let mut n = 0;
        for (i, &ch) in buf.iter().enumerate() {
            if self.end_char == 0 {
                match ch {
                    b'\t' | b'\x0b' | b'\n' | b'\x0c' => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i + 1;
                        let ncells = self.terminate_cell(ch == b'\t');
                        if ch == b'\n' || ch == b'\x0c' {
                            self.lines.push(Vec::new());
                            if ch == b'\x0c' || ncells == 1 {
                                self.flush_no_defers();
                            }
                        }
                    }
                    ESCAPE => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i;
                        self.end_char = ESCAPE;
                    }
                    _ => {}
                }
            } else if ch == self.end_char {
                let j = i + 1;
                self.append(&buf[n..j]);
                n = i + 1;
                self.end_escape();
            }
        }
        self.append(&buf[n..]);
    }

    pub fn write_str(&mut self, s: &str) {
        self.write(s.as_bytes());
    }

    /// Everything written out so far, taken.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_and_right_aligned_tables_match_go() {
        let mut t = TabWriter::new(0, 0, 2, b' ', 0);
        t.write_str("\nsource\tseen\tnotes\n");
        t.write_str("recordings\t12\ta=1 b=2\n");
        t.write_str("history\t3\t\n");
        t.flush();
        assert_eq!(
            String::from_utf8(t.take()).unwrap(),
            "\nsource      seen  notes\nrecordings  12    a=1 b=2\nhistory     3     \n"
        );
        let mut t = TabWriter::new(0, 0, 2, b' ', ALIGN_RIGHT);
        t.write_str("  runs\t979\t\n");
        t.write_str("  run_relics\t12345\t\n");
        t.flush();
        assert_eq!(
            String::from_utf8(t.take()).unwrap(),
            "          runs    979\n    run_relics  12345\n"
        );
    }
}
