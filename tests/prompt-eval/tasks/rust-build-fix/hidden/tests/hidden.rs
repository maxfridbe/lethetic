use shapes::*;
#[test] fn scale() { let r = Rect { w: 1.0, h: 2.0 }.scale(3 as _); assert_eq!(r.area(), 18.0); }
#[test] fn total() { assert_eq!(total_area(&vec![Rect{w:1.25,h:1.0}, Rect{w:1.25,h:1.0}]), 2.5); }
#[test] fn longest() { assert_eq!(Rect{w:1.0,h:4.0}.longest(), 4.0); }
