use crossterm::{
    cursor,
    style::{self, Color, ContentStyle},
    QueueableCommand,
};
use std::io::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub underline: bool,
    pub width: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Color::Reset,
            bg: Color::Reset,
            bold: false,
            underline: false,
            width: 1,
        }
    }
}

pub struct Renderer {
    width: u16,
    height: u16,
    prev_buffer: Vec<Cell>,
    curr_buffer: Vec<Cell>,
}

impl Renderer {
    pub fn new(width: u16, height: u16) -> Self {
        let size = (width as usize) * (height as usize);
        Self {
            width,
            height,
            prev_buffer: vec![Cell::default(); size],
            curr_buffer: vec![Cell::default(); size],
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
        let size = (width as usize) * (height as usize);
        self.prev_buffer = vec![
            Cell {
                ch: '\0',
                fg: Color::Reset,
                bg: Color::Reset,
                bold: false,
                underline: false,
                width: 1,
            };
            size
        ];
        self.curr_buffer = vec![Cell::default(); size];
    }

    pub fn set_cell(&mut self, x: u16, y: u16, cell: Cell) {
        // Zero-width characters (combining marks, variation selectors) must not overwrite
        // cells with orphaned `width == 0` sentinels (which `present()` skips as wide-char trails).
        if cell.width == 0 {
            return;
        }
        if x < self.width && y < self.height {
            let idx = (y as usize) * (self.width as usize) + (x as usize);

            // If the cell to the left was double-width, writing to x invalidates it
            if x > 0 {
                let left_idx = idx - 1;
                if self.curr_buffer[left_idx].width > 1 {
                    self.curr_buffer[left_idx].ch = ' ';
                    self.curr_buffer[left_idx].width = 1;
                }
            }

            // If the cell we are overwriting was double-width, invalidate its continuation cell
            if self.curr_buffer[idx].width > 1 && (x + 1) < self.width {
                self.curr_buffer[idx + 1] = Cell {
                    ch: ' ',
                    width: 1,
                    fg: self.curr_buffer[idx].fg,
                    bg: self.curr_buffer[idx].bg,
                    bold: false,
                    underline: false,
                };
            }

            // If new cell is double-width but at the very right edge of screen, downgrade to space
            if cell.width > 1 && x + 1 >= self.width {
                self.curr_buffer[idx] = Cell {
                    ch: ' ',
                    width: 1,
                    fg: cell.fg,
                    bg: cell.bg,
                    bold: cell.bold,
                    underline: cell.underline,
                };
                return;
            }

            self.curr_buffer[idx] = cell;

            // If double-width, mark the next cell as a zero-width continuation cell
            if cell.width > 1 && (x + 1) < self.width {
                // If the next cell was itself double-width, clear its continuation cell
                if self.curr_buffer[idx + 1].width > 1 && (x + 2) < self.width {
                    self.curr_buffer[idx + 2] = Cell {
                        ch: ' ',
                        width: 1,
                        fg: self.curr_buffer[idx + 1].fg,
                        bg: self.curr_buffer[idx + 1].bg,
                        bold: false,
                        underline: false,
                    };
                }
                self.curr_buffer[idx + 1] = Cell {
                    ch: ' ',
                    fg: cell.fg,
                    bg: cell.bg,
                    bold: cell.bold,
                    underline: cell.underline,
                    width: 0,
                };
            }
        }
    }

    pub fn clear(&mut self) {
        for cell in self.curr_buffer.iter_mut() {
            *cell = Cell::default();
        }
    }

    pub fn invalidate(&mut self) {
        for cell in self.prev_buffer.iter_mut() {
            *cell = Cell {
                ch: '\0',
                fg: Color::Reset,
                bg: Color::Reset,
                bold: false,
                underline: false,
                width: 1,
            };
        }
    }

    #[allow(dead_code)]
    pub fn get_cell(&self, x: u16, y: u16) -> Cell {
        if x < self.width && y < self.height {
            let idx = (y as usize) * (self.width as usize) + (x as usize);
            self.curr_buffer[idx]
        } else {
            Cell::default()
        }
    }

    pub fn present<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        let mut last_style = ContentStyle::default();
        let mut term_cursor: Option<(u16, u16)> = None;
        let mut wrote_any = false;

        for y in 0..self.height {
            let mut x = 0;
            while x < self.width {
                let idx = (y as usize) * (self.width as usize) + (x as usize);
                let curr = self.curr_buffer[idx];
                let prev = self.prev_buffer[idx];

                if curr.width == 0 {
                    x += 1;
                    continue;
                }

                let step = (curr.width as u16).max(1);

                // Avoid printing to the bottom-right corner cell (width - 1, height - 1)
                // which triggers auto-margin line wrap / vertical scroll in many terminals.
                if y + 1 == self.height && x + step >= self.width && self.width > 1 && self.height > 1 {
                    x += step;
                    continue;
                }

                if curr != prev {
                    if term_cursor != Some((x, y)) {
                        writer.queue(cursor::MoveTo(x, y))?;
                    }

                    let mut style = ContentStyle {
                        foreground_color: Some(curr.fg),
                        background_color: Some(curr.bg),
                        ..Default::default()
                    };
                    
                    if curr.bold {
                        style.attributes.set(style::Attribute::Bold);
                    }
                    if curr.underline {
                        style.attributes.set(style::Attribute::Underlined);
                    }

                    if style != last_style {
                        if last_style.attributes != style.attributes || curr.bg == Color::Reset {
                            writer.queue(style::SetAttribute(style::Attribute::Reset))?;
                        }
                        writer.queue(style::SetStyle(style))?;
                        last_style = style;
                    }

                    writer.queue(style::Print(curr.ch))?;
                    wrote_any = true;
                    // Non-ASCII characters (CJK, box-drawing, triangles ▼/►) can have
                    // East Asian Ambiguous width discrepancies across terminal fonts/locales;
                    // force an explicit MoveTo on the next cell to prevent horizontal drift or wrap.
                    if curr.ch.is_ascii() {
                        term_cursor = Some((x + step, y));
                    } else {
                        term_cursor = None;
                    }
                }
                x += step;
            }
        }

        if wrote_any {
            // Reset SGR attributes at frame end so bold/underline never bleed into the next frame.
            writer.queue(style::SetAttribute(style::Attribute::Reset))?;
        }
        self.prev_buffer.copy_from_slice(&self.curr_buffer);
        writer.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_renderer_wide_character_cells() {
        let mut r = Renderer::new(10, 2);
        // Set '日' (width 2) at (0, 0)
        r.set_cell(0, 0, Cell { ch: '日', width: 2, ..Default::default() });
        assert_eq!(r.curr_buffer[0].ch, '日');
        assert_eq!(r.curr_buffer[0].width, 2);
        assert_eq!(r.curr_buffer[1].width, 0);

        // Set '本' (width 2) at (2, 0)
        r.set_cell(2, 0, Cell { ch: '本', width: 2, ..Default::default() });
        assert_eq!(r.curr_buffer[2].ch, '本');
        assert_eq!(r.curr_buffer[2].width, 2);
        assert_eq!(r.curr_buffer[3].width, 0);

        // Overwrite cell at (1, 0) with 'a' (width 1): should invalidate '日' at (0, 0)
        r.set_cell(1, 0, Cell { ch: 'a', width: 1, ..Default::default() });
        assert_eq!(r.curr_buffer[0].ch, ' ');
        assert_eq!(r.curr_buffer[0].width, 1);
        assert_eq!(r.curr_buffer[1].ch, 'a');
        assert_eq!(r.curr_buffer[1].width, 1);

        let mut output = Vec::new();
        r.present(&mut output).unwrap();
        assert!(!output.is_empty());
    }

    #[test]
    fn test_renderer_invalidate() {
        let mut r = Renderer::new(10, 2);
        r.set_cell(2, 0, Cell { ch: 'X', bg: Color::AnsiValue(236), fg: Color::White, ..Default::default() });
        let mut out1 = Vec::new();
        r.present(&mut out1).unwrap();
        assert!(!out1.is_empty());

        r.invalidate();
        assert_eq!(r.prev_buffer[0].ch, '\0');
    }

    #[test]
    fn test_renderer_color_reset_transition_emits_attribute_reset() {
        let mut r = Renderer::new(10, 2);
        // Frame 1: Dialog cell with dark background
        r.set_cell(2, 0, Cell { ch: 'X', bg: Color::AnsiValue(236), fg: Color::White, width: 1, ..Default::default() });
        let mut out1 = Vec::new();
        r.present(&mut out1).unwrap();

        // Frame 2: Dialog dismissed, cell reset to normal empty space with Color::Reset
        r.set_cell(2, 0, Cell { ch: ' ', bg: Color::Reset, fg: Color::Reset, width: 1, ..Default::default() });
        let mut out2 = Vec::new();
        r.present(&mut out2).unwrap();

        let out_str = String::from_utf8_lossy(&out2);
        // Must contain ESC[0m or ESC[m (reset attributes) to prevent BCE background color ghosting
        assert!(out_str.contains("\x1b[0m") || out_str.contains("\x1b[m"),
            "Frame 2 output must contain attribute reset sequence when transitioning to Color::Reset, got: {:?}", out_str);
    }

    #[test]
    fn test_renderer_ignores_zero_width_cells_and_resets_sgr_between_frames() {
        let mut r = Renderer::new(10, 2);
        // Zero-width combining character must not create orphaned width==0 cell
        r.set_cell(0, 0, Cell { ch: 'A', width: 1, ..Default::default() });
        r.set_cell(0, 0, Cell { ch: '\u{FE0F}', width: 0, ..Default::default() });
        assert_eq!(r.get_cell(0, 0).ch, 'A');
        assert_eq!(r.get_cell(0, 0).width, 1);

        // Frame 1 ends with bold cell -> present() must emit trailing Attribute::Reset
        r.set_cell(1, 0, Cell { ch: 'B', fg: Color::White, bg: Color::Blue, bold: true, width: 1, ..Default::default() });
        let mut out1 = Vec::new();
        r.present(&mut out1).unwrap();
        let s1 = String::from_utf8_lossy(&out1);
        assert!(s1.ends_with("\x1b[0m") || s1.ends_with("\x1b[m"),
            "Frame 1 must end with SGR reset so bold never bleeds into Frame 2, got: {:?}", s1);
    }
}

