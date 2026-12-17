use box_model::input::Ratio;

#[test]
fn the_two_ends_of_an_edge_are_zero_and_the_largest_ratio() {
    for extent in [2, 672, 1908, 65_535] {
        assert_eq!(Ratio::of(0, extent), Ratio(0));
        assert_eq!(Ratio::of(extent - 1, extent), Ratio(u16::MAX));
        assert_eq!(Ratio(0).on(extent), 0);
        assert_eq!(Ratio(u16::MAX).on(extent), extent - 1);
    }
}

#[test]
fn every_pixel_comes_back_to_itself() {
    for extent in [
        1, 2, 3, 480, 672, 720, 1080, 1908, 1920, 3840, 50_000, 65_536,
    ] {
        for position in 0..extent {
            assert_eq!(
                Ratio::of(position, extent).on(extent),
                position,
                "边长 {extent}"
            );
        }
    }
}

#[test]
fn a_position_keeps_its_place_between_the_two_ends_when_the_picture_is_scaled() {
    // 两端对齐：三个像素中位于正中的一个，在其他边长上仍位于正中。
    let middle = Ratio::of(1, 3);

    assert_eq!(middle.on(5), 2);
    assert_eq!(middle.on(101), 50);
    assert_eq!(middle.on(1909), 954);
}

#[test]
fn a_position_past_the_edge_counts_as_the_edge() {
    assert_eq!(Ratio::of(5_000, 1908), Ratio(u16::MAX));
    assert_eq!(Ratio::of(7, 0), Ratio(u16::MAX));
    assert_eq!(Ratio::of(0, 0), Ratio(0));
    assert_eq!(Ratio(40_000).on(0), 0);
    assert_eq!(Ratio(40_000).on(1), 0);
}
