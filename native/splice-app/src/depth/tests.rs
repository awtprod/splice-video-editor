use splice_engine::maps::depth_value;

use super::*;

#[test]
fn a_distance_is_taken_with_what_is_round_it() {
    // (Open at one end: a tenth of the depth either way.)
    assert_eq!(round_a(50.0, [0.0, 100.0, 0.0]), [40.0, 60.0]);
    assert_eq!(round_a(50.0, [30.0, 100.0, 5.0]), [40.0, 60.0]);
    assert_eq!(round_a(50.0, [20.0, 30.0, 5.0]), [45.0, 55.0], "as wide as it was");
    assert_eq!(round_a(3.0, [0.0, 100.0, 0.0]), [0.0, 13.0]);
    // Beyond the measured ends there is still something taken.
    assert_eq!(round_a(-20.0, [0.0, 100.0, 0.0]), [0.0, 10.0]);
    assert_eq!(round_a(120.0, [0.0, 100.0, 0.0]), [90.0, 100.0]);
}

#[test]
fn the_distance_at_a_place_is_the_middle_one_there() {
    let mut d = vec![depth_value(70.0); 20 * 10];
    // (A speck, and the left half's lower part.)
    d[5 * 20 + 15] = depth_value(5.0);
    (0..200).filter(|i| i % 20 < 10 && i / 20 >= 5).for_each(|i| d[i] = depth_value(30.0));
    let map = Map { width: 20, height: 10, data: Data::Depth(d) };
    let near = |at, v: f64| assert!((there(&map, at).unwrap() - v).abs() < 0.1, "{at:?}");
    near([0.775, 0.55], 70.0);
    near([0.2, 0.9], 30.0);
    near([0.0, 0.0], 70.0);
    near([0.999, 0.999], 70.0);
    for out in [[-0.01, 0.5], [0.5, 1.0], [1.0, 0.5]] {
        assert_eq!(there(&map, out), None, "{out:?}");
    }
}
