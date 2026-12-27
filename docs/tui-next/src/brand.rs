use crate::kit::*;

pub fn signature(s: &mut Sheet, r: Rect) {
    crate::signature::wordmark(s.ascii, |row, text| {
        if s.ascii {
            s.bold(r.x, r.y + row, Focus, text);
        } else {
            s.text(r.x, r.y + row, Focus, text);
        }
    });
}

pub fn wave(s: &mut Sheet, r: Rect) {
    if !s.ascii {
        crate::signature::wave(r, |x, y, ink, ch| {
            s.text(x, y, ink, &ch.to_string());
        });
    }
}
