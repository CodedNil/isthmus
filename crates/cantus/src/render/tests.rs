use super::*;
use isthmus::Arena;
#[test]
fn text_shaping() {
    install_fonts();
    let width = |text: &str| Line::new(text, 20.0, 400.0).text.width;
    assert!(width("AV") < width("A") + width("V"), "kerning pairs tighten");
    assert!((width("e\u{301}") - width("e")).abs() < 1e-3, "a combining mark adds no advance");
}

#[test]
fn font_residency() {
    install_fonts();
    let mut arena = Arena::default();
    let held = Line::new("Held lyric", 14.0, 700.0).cached_distance();
    let sample = |arena: &mut Arena, line: &Line| {
        let placed = line.placed(arena, Vec2::ZERO);
        Text::on(placed, &arena.shared).distance_at(vec2(5.0, 0.0))
    };
    let reference = sample(&mut arena, &held);
    let mut peak = 0;
    for index in 0..800 {
        arena.begin_frame();
        let line =
            Line::new("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789", 14.0, 100.0 + index as f32);
        line.placed(&mut arena, Vec2::ZERO);
        peak = peak.max(arena.shared.len());
    }
    arena.begin_frame();
    assert_eq!(sample(&mut arena, &held), reference);
    assert_eq!(sample(&mut Arena::default(), &held), reference);
    let reused = Line::new("Held lyric", 14.0, 700.0).cached_distance();
    let before = arena.shared.len();
    held.placed(&mut arena, Vec2::ZERO);
    assert_eq!(arena.shared.len(), before, "a line already placed this frame was written again");
    reused.placed(&mut arena, Vec2::ZERO);
    let records = reused.text.count as usize * 5 + 4;
    assert!(arena.shared.len() - before <= records, "live fields were rebuilt after source-run eviction");
    assert!(peak < 64 * 1024, "obsolete font axes accumulated {peak} words");
}
