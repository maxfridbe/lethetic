pub struct Rect { pub w: f64, pub h: f64 }

impl Rect {
    pub fn area(&self) -> f64 { self.w * self.h }
    pub fn scale(&self, k: i32) -> Rect { Rect { w: self.w * k, h: self.h * k } }
    pub fn longest(&self) -> f64 { let m = if self.w > self.h { self.w } else { self.h }; m }
}

pub fn total_area(rs: &Vec<Rect>) -> f64 {
    let mut t = 0.0;
    for r in rs { t += r.area() }
    t.round()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn area() { assert_eq!(Rect { w: 2.0, h: 3.0 }.area(), 6.0); }
}
