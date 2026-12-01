use super::film_label;

#[test]
fn film_labels_cut_on_characters_not_bytes() {
    // byte 13 falls inside '限'
    assert_eq!(film_label("202407層三限定訂閱圖(4)"), "202407層三限定訂閱圖…");
    assert_eq!(film_label("写真"), "写真");
    // exactly 14 characters (42 bytes) is shown whole
    assert_eq!(film_label("一二三四五六七八九十一二三四"), "一二三四五六七八九十一二三四");
    assert_eq!(film_label("IMG_20240712_153012"), "IMG_20240712_…");
    assert_eq!(film_label("DSC_0001"), "DSC_0001");
    assert_eq!(film_label(""), "");
}
