//! Unit tests on synthetic inputs; `affinity_import_licensed_real_files` in `tests/import.rs` covers public Affinity documents.

//! Adapted from VectorCraft crates/affinity/src/tests.rs at
//! d522c1d7be4035bd4f4a84cd6ebfca44f5155092. MIT OR Apache-2.0.
//! Copyright (c) 2026 ArtCraft Team and the VectorCraft contributors.

mod preview {
    use crate::container::header;
    use crate::*;
    use proptest::prelude::*;

    fn fixture() -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(13u32.to_be_bytes());
        png.extend(b"IHDR");
        png.extend(2u32.to_be_bytes());
        png.extend(1u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0]);
        png.extend(crc32fast::hash(&png[12..]).to_be_bytes());
        png.extend([0; 4]);
        png.extend(b"IDAT");
        png.extend(crc32fast::hash(b"IDAT").to_be_bytes());
        png.extend([0; 4]);
        png.extend(b"IEND");
        png.extend(crc32fast::hash(b"IEND").to_be_bytes());
        let mut b = vec![0; 72];
        b[..4].copy_from_slice(MAGIC);
        b[4..6].copy_from_slice(&12u16.to_le_bytes());
        b[8..12].copy_from_slice(b"nsrP");
        b[12..16].copy_from_slice(b"#Inf");
        b[24..32].copy_from_slice(&72u64.to_le_bytes());
        b[64..68].copy_from_slice(b"Prot");
        b.extend(b"\xff\xff\xff\xffThmb");
        b.extend(1u32.to_le_bytes());
        b.extend((png.len() as u32 + 13).to_le_bytes());
        b.extend(29u32.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend((png.len() as u32).to_le_bytes());
        b.push(1);
        b.extend(png);
        b
    }

    #[test]
    fn indexed_preview_and_header() {
        let b = fixture();
        assert_eq!(header(&b).unwrap().version, 12);
        let p = preview(&b).unwrap();
        assert_eq!((p.width, p.height), (2, 1));
        assert_eq!(p.png, &b[101..]);
    }

    #[test]
    fn every_truncation_is_rejected() {
        let b = fixture();
        for end in 0..b.len() {
            assert!(preview(&b[..end]).is_err(), "{end}");
        }
    }

    #[test]
    fn rejects_assets_versions_offsets_lengths_and_bombs() {
        let b = fixture();
        for (offset, value) in [
            (4, 13u16.to_le_bytes().to_vec()),
            (8, b"urBR".to_vec()),
            (24, u64::MAX.to_le_bytes().to_vec()),
            (24, 1u64.to_le_bytes().to_vec()),
            (24, 0u64.to_le_bytes().to_vec()),
            (84, u32::MAX.to_le_bytes().to_vec()),
            (88, 30u32.to_le_bytes().to_vec()),
            (96, u32::MAX.to_le_bytes().to_vec()),
            (117, 5000u32.to_be_bytes().to_vec()),
        ] {
            let mut broken = b.clone();
            broken[offset..offset + value.len()].copy_from_slice(&value);
            if offset == 4 {
                assert_eq!(&broken[8..12], b"nsrP");
                assert_eq!(preview(&broken).unwrap_err(), Error::Unsupported("unknown container version"));
            } else {
                assert!(preview(&broken).is_err(), "offset {offset}");
            }
        }
        // Versions 8 to 11 store the same record (checked on public Affinity 1 and 2 files).
        for version in 8..12 {
            let mut legacy = b.clone();
            legacy[4..6].copy_from_slice(&(version as u16).to_le_bytes());
            assert!(preview(&legacy).is_ok());
        }
        // Flags 4 and 8 occur in real files; the low two bits mark other container variants.
        for (flags, ok) in [(4u16, true), (8, true), (1, false), (2, false)] {
            let mut variant = b.clone();
            variant[6..8].copy_from_slice(&flags.to_le_bytes());
            assert_eq!(preview(&variant).is_ok(), ok, "flags {flags}");
        }
        let mut old = b.clone();
        old[4..6].copy_from_slice(&7u16.to_le_bytes());
        assert!(matches!(preview(&old), Err(Error::Unsupported(_))));
    }

    #[test]
    fn an_unindexed_png_or_resource_is_never_used() {
        let mut b = fixture();
        b[24..32].copy_from_slice(&0u64.to_le_bytes());
        assert!(preview(&b).is_err());
        b[24..32].copy_from_slice(&72u64.to_le_bytes());
        b[76..80].copy_from_slice(b"Meta");
        assert!(preview(&b).is_err());
    }

    #[test]
    fn every_chunk_checksum_including_the_end_is_checked() {
        let b = fixture();
        for at in [130, b.len() - 1] {
            let mut damaged = b.clone();
            damaged[at] ^= 1;
            assert_eq!(preview(&damaged).unwrap_err(), Error::Malformed("PNG chunk checksum"));
        }
        let mut ancillary = vec![0; 4];
        ancillary.extend(b"tEXt");
        ancillary.extend(crc32fast::hash(b"tEXt").to_be_bytes());
        let mut with_ancillary = b.clone();
        let at = b.len() - 12;
        with_ancillary.splice(at..at, ancillary);
        let png_length = (with_ancillary.len() - 101) as u32;
        with_ancillary[84..88].copy_from_slice(&(png_length + 13).to_le_bytes());
        with_ancillary[96..100].copy_from_slice(&png_length.to_le_bytes());
        assert!(preview(&with_ancillary).is_ok());
        with_ancillary[at + 8] ^= 1;
        assert_eq!(preview(&with_ancillary).unwrap_err(), Error::Malformed("PNG chunk checksum"));
    }

    #[test]
    fn compressed_metadata_and_animation_are_not_preview_support() {
        for kind in [b"zTXt", b"iTXt", b"iCCP", b"acTL", b"fcTL", b"fdAT"] {
            let mut extra = vec![0; 4];
            extra.extend(kind);
            extra.extend(crc32fast::hash(kind).to_be_bytes());
            let mut b = fixture();
            let at = b.len() - 12;
            b.splice(at..at, extra);
            let length = (b.len() - 101) as u32;
            b[84..88].copy_from_slice(&(length + 13).to_le_bytes());
            b[96..100].copy_from_slice(&length.to_le_bytes());
            assert!(matches!(preview(&b), Err(Error::Unsupported(_))));
        }
    }

    #[test]
    fn critical_chunks_follow_a_single_complete_png_layout() {
        fn with_chunks(kinds: &[&[u8; 4]]) -> Vec<u8> {
            let original = fixture();
            let mut b = original[..134].to_vec(); // File, record and complete first IHDR.
            for kind in kinds {
                b.extend([0; 4]);
                b.extend(*kind);
                b.extend(crc32fast::hash(*kind).to_be_bytes());
            }
            let length = (b.len() - 101) as u32;
            b[84..88].copy_from_slice(&(length + 13).to_le_bytes());
            b[96..100].copy_from_slice(&length.to_le_bytes());
            b
        }
        assert!(preview(&with_chunks(&[b"IDAT", b"IDAT", b"IEND"])).is_ok());
        // PNG readers must not reject an otherwise valid unknown ancillary chunk just
        // because its reserved (third-letter) bit is set; future versions can define it.
        assert!(preview(&with_chunks(&[b"abct", b"IDAT", b"IEND"])).is_ok());
        for kinds in [
            vec![b"IEND"],
            vec![b"IDAT", b"IHDR", b"IEND"],
            vec![b"PLTE", b"PLTE", b"IDAT", b"IEND"],
            vec![b"IDAT", b"PLTE", b"IEND"],
            vec![b"IDAT", b"tEXt", b"IDAT", b"IEND"],
            vec![b"ABCD", b"IDAT", b"IEND"],
            vec![b"IDAT", b"IEND", b"tEXt"],
        ] {
            assert!(preview(&with_chunks(&kinds)).is_err(), "{kinds:?}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn arbitrary_input_never_panics(b in prop::collection::vec(any::<u8>(), 0..2048)) {
            let _ = header(&b);
            let _ = preview(&b);
        }
        #[test]
        fn mutations_never_panic(edits in prop::collection::vec((0usize..200, any::<u8>()), 0..32)) {
            let mut b = fixture();
            for (i, value) in edits { if let Some(v) = b.get_mut(i) { *v = value; } }
            let _ = preview(&b);
        }
    }
}

mod archive {
    use crate::Error;
    use crate::container::{Archive, Limits};
    use crate::stream::{self, Kind, Tag, Value};
    use crate::synth::{self, F, Method, tag};
    use proptest::prelude::*;

    fn doc() -> Vec<u8> {
        synth::stream(&[
            (tag(b"Desc"), F::Str("Document".into())),
            (tag(b"Visi"), F::Bool(true)),
            (tag(b"Xfrm"), F::F64s(vec![1.0, 0.0, 5.0, 0.0, 1.0, -2.0])),
            (tag(b"Colr"), F::Def(7, vec![tag(b"RGBA")], vec![(tag(b"_col"), F::Struct([0u8; 16].to_vec()))])),
            (tag(b"Same"), F::Ref(7)),
            (tag(b"Null"), F::Null),
            (tag(b"Kids"), F::Shared(vec![F::Def(8, vec![tag(b"Grup"), tag(b"Node")], vec![(tag(b"Desc"), F::Str("g".into()))]), F::Ref(8)])),
            (tag(b"Crvs"), F::Obj(tag(b"PCvD"), vec![(tag(b"Data"), F::Pos(vec![F::U8(0), F::U32(1), F::Bool(true), F::Records(18, vec![vec![0; 18]; 4])]))])),
            (tag(b"Enum"), F::Enum(2, 1)),
            (tag(b"Tile"), F::Entry("d/3".into())),
            (tag(b"Stat"), F::U8s(vec![4, 0, 2])),
        ])
    }

    #[test]
    fn every_method_round_trips_with_checksums() {
        let d = doc();
        for method in [Method::Stored, Method::Zlib, Method::Zstd] {
            let file = synth::container(&[("doc.dat", &d, method), ("d/3", b"tile", method)], None);
            let mut a = Archive::open(&file, Limits::default()).unwrap();
            assert_eq!(a.header.version, 12);
            assert_eq!(a.read("doc.dat").unwrap(), d);
            assert_eq!(a.read("d/3").unwrap(), b"tile");
            assert_eq!(a.extracted(), d.len() + 4);
            assert!(a.read("missing").is_err());
        }
    }

    #[test]
    fn the_stream_parses_into_shared_objects_and_links() {
        let s = stream::parse(&doc()).unwrap();
        let root = &s.objects[s.root];
        assert_eq!(root.class, Tag::of(b"Pers"));
        assert_eq!(root.get(Tag::of(b"Desc")), Some(&Value::Str("Document".into())));
        assert_eq!(root.get(Tag::of(b"Xfrm")), Some(&Value::Floats(vec![1.0, 0.0, 5.0, 0.0, 1.0, -2.0])));
        let (Some(Value::Obj(Some(a))), Some(Value::Obj(Some(b)))) = (root.get(Tag::of(b"Colr")), root.get(Tag::of(b"Same"))) else { panic!() };
        assert_eq!(a, b);
        assert_eq!(s.objects[*a].class, Tag::of(b"RGBA"));
        assert_eq!(s.objects[*a].kind, Kind::Shared);
        let Some(Value::Array(kids)) = root.get(Tag::of(b"Kids")) else { panic!() };
        assert_eq!(kids[0], kids[1]);
        let Value::Obj(Some(g)) = kids[0] else { panic!() };
        assert_eq!(s.objects[g].chain, vec![Tag::of(b"Grup"), Tag::of(b"Node")]);
        assert_eq!(root.get(Tag::of(b"Enum")), Some(&Value::Enum { id: 2, version: 1 }));
        assert_eq!(root.get(Tag::of(b"Tile")), Some(&Value::Entry("d/3".into())));
        assert_eq!(root.get(Tag::of(b"Null")), Some(&Value::Obj(None)));
    }

    #[test]
    fn checksums_sizes_and_budgets_are_enforced() {
        let d = doc();
        let file = synth::container(&[("doc.dat", &d, Method::Zstd)], None);
        // Flip a byte inside the compressed payload, past the "#Fil" tag at offset 72.
        let mut broken = file.clone();
        broken[90] ^= 0x55;
        let mut a = Archive::open(&broken, Limits::default()).unwrap();
        assert!(a.read("doc.dat").is_err());
        let mut a = Archive::open(&file, Limits { max_entry: d.len() - 1, max_total: usize::MAX, ..Limits::default() }).unwrap();
        assert!(matches!(a.read("doc.dat"), Err(Error::Limit(_))));
        let mut a = Archive::open(&file, Limits { max_entry: usize::MAX, max_total: d.len() + 1, ..Limits::default() }).unwrap();
        a.read("doc.dat").unwrap();
        assert!(matches!(a.read("doc.dat"), Err(Error::Limit(_))));
    }

    #[test]
    fn archive_entry_names_share_a_size_limit() {
        let names: Vec<String> = (0..513).map(|i| format!("{i:04}-{}", "n".repeat(65_530))).collect();
        let mut entries = vec![("doc.dat", &[][..], Method::Stored)];
        entries.extend(names.iter().map(|name| (name.as_str(), &[][..], Method::Stored)));
        let bytes = synth::container(&entries, None);
        assert!(matches!(Archive::open(&bytes, Limits::default()), Err(Error::Limit("archive entry names too large"))));
    }

    #[test]
    fn a_declared_size_smaller_than_the_data_is_rejected_not_truncated() {
        let big = vec![7u8; 1 << 20];
        let mut file = synth::container(&[("doc.dat", &big, Method::Zlib)], None);
        // Rewrite the declared size in the table to 1 KiB: decoding must stop and fail.
        let fat = u64::from_le_bytes(file[16..24].try_into().unwrap()) as usize;
        let size_at = fat + 59 + 5 + 8;
        file[size_at..size_at + 8].copy_from_slice(&1024u64.to_le_bytes());
        let mut a = Archive::open(&file, Limits::default()).unwrap();
        assert_eq!(a.read("doc.dat").unwrap_err(), Error::Malformed("archive entry size mismatch"));
    }

    #[test]
    fn libraries_and_cyclic_tables_are_rejected() {
        let d = doc();
        let mut file = synth::container(&[("doc.dat", &d, Method::Stored)], None);
        let mut library = file.clone();
        library[8..12].copy_from_slice(b"rAsA");
        assert!(matches!(Archive::open(&library, Limits::default()), Err(Error::Unsupported(_))));
        let fat = u64::from_le_bytes(file[16..24].try_into().unwrap());
        let at = fat as usize + 4;
        file[at..at + 8].copy_from_slice(&fat.to_le_bytes());
        assert_eq!(Archive::open(&file, Limits::default()).unwrap_err(), Error::Malformed("allocation tables form a cycle"));
    }

    #[test]
    fn directory_records_count_against_the_archive_record_limit() {
        let d = doc();
        let mut file = synth::container(&[("doc.dat", &d, Method::Stored)], None);
        let limits = Limits { max_objects: 1, ..Limits::default() };
        assert!(Archive::open(&file, limits).is_ok(), "one file record is within a limit of one");
        // The table's directory count sits after its tag, next, date, 24 reserved bytes, file count and 8 bytes.
        let fat = u64::from_le_bytes(file[16..24].try_into().unwrap()) as usize;
        let dirs = fat + 4 + 8 + 8 + 24 + 4 + 8;
        file[dirs..dirs + 2].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(Archive::open(&file, limits).unwrap_err(), Error::Limit("archive record count"));
    }

    #[test]
    fn hostile_streams_fail_cleanly() {
        let deep = (0..2000).fold(Vec::new(), |inner, _| vec![(tag(b"Chld"), F::Obj(tag(b"Grup"), inner))]);
        assert_eq!(stream::parse(&synth::stream(&deep)).unwrap_err(), Error::Limit("objects nested too deeply"));
        // An array claiming four billion elements in a few bytes.
        let huge = synth::stream(&[(tag(b"Big_"), F::Raw(vec![0x81, b'_', b'g', b'i', b'B', 0xff, 0xff, 0xff, 0xff, 0]))]);
        assert_eq!(stream::parse(&huge).unwrap_err(), Error::Malformed("array longer than its data"));
        let forward = synth::stream(&[(tag(b"Link"), F::Ref(99))]);
        assert!(stream::parse(&forward).is_err());
        let twice = synth::stream(&[(tag(b"A___"), F::Def(1, vec![tag(b"RGBA")], vec![])), (tag(b"B___"), F::Def(1, vec![tag(b"RGBA")], vec![]))]);
        assert!(stream::parse(&twice).is_err());
        let unknown = synth::stream(&[(tag(b"X___"), F::Raw(vec![0x0b, 1, 2, 3, 4]))]);
        assert!(matches!(stream::parse(&unknown), Err(Error::Unsupported(_))));
        let d = doc();
        for end in 0..d.len() {
            assert!(stream::parse(&d[..end]).is_err(), "{end}");
        }
    }

    #[test]
    fn a_small_compressed_entry_cannot_make_the_stream_allocate_gigabytes() {
        // Each decoded value takes about 40 bytes, and a bool array packs eight in a byte: 16 MiB
        // of zero bits, a few KiB once compressed, would ask for 2^27 values (about 4 GiB). An
        // array of one-byte values just past the budget fails the same way, before allocating.
        let field = |code: u8, n: u32, data: usize| {
            let mut f = vec![0x80 | code];
            f.extend(tag(b"Big_").0.to_le_bytes());
            f.extend(n.to_le_bytes());
            f.resize(f.len() + data, 0);
            F::Raw(f)
        };
        let bools = 1u32 << 27;
        let bytes = u32::try_from(stream::MAX_VALUES).unwrap() + 1;
        for f in [field(0x29, bools, (bools / 8) as usize), field(0x01, bytes, bytes as usize)] {
            let d = synth::stream(&[(tag(b"Big_"), f)]);
            let file = synth::container(&[("doc.dat", &d, Method::Zstd)], None);
            assert!(file.len() < d.len() / 100, "{} of {}", file.len(), d.len());
            let entry = Archive::open(&file, Limits::default()).unwrap().read("doc.dat").unwrap();
            assert_eq!(stream::parse(&entry).unwrap_err(), Error::Limit("too many values in the document stream"));
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn mutated_containers_and_streams_never_panic(edits in prop::collection::vec((0usize..4096, any::<u8>()), 1..24)) {
            let d = doc();
            for method in [Method::Stored, Method::Zlib, Method::Zstd] {
                let mut file = synth::container(&[("doc.dat", &d, method)], None);
                for (i, v) in &edits {
                    let n = file.len();
                    file[i % n] = *v;
                }
                if let Ok(bytes) = Archive::open(&file, Limits::default()).and_then(|mut a| a.read("doc.dat")) {
                    let _ = stream::parse(&bytes);
                }
            }
            let mut s = d.clone();
            for (i, v) in &edits {
                let n = s.len();
                s[i % n] = *v;
            }
            let _ = stream::parse(&s);
        }
    }
}

mod bounds {
    use crate::synth::{self, F, Method, tag};
    use crate::{Error, Limits};

    fn document(children: Vec<F>) -> Vec<u8> {
        let children = children
            .into_iter()
            .enumerate()
            .map(|(i, child)| match child {
                F::Obj(class, fields) => F::Def(1000 + i as u32, vec![class], fields),
                other => other,
            })
            .collect();
        let data = synth::stream(&[(
            tag(b"DocR"),
            F::Obj(tag(b"DocN"), vec![(tag(b"Chld"), F::Objs(tag(b"Sprd"), vec![vec![(tag(b"Chld"), F::Shared(children))]]))]),
        )]);
        synth::container(&[("doc.dat", &data, Method::Stored)], None)
    }

    #[test]
    fn repeated_null_arrays_exhaust_the_document_work_budget() {
        for field in [b"Chld", b"FiEf", b"BFFl", b"LIFl", b"LILn", b"AdCh"] {
            let mut fields = vec![
                (tag(b"Shpe"), F::Obj(tag(b"ShNR"), vec![])),
                (tag(b"ShpB"), F::F64s(vec![0., 0., 20., 20.])),
                (tag(field), F::Shared(vec![F::Null; 1_000_000])),
            ];
            if field == b"LILn" {
                fields.push((tag(b"LIFl"), F::Shared(vec![])));
            }
            let mut children = vec![F::Def(7, vec![tag(b"ShpN")], fields)];
            children.extend(std::iter::repeat_n(F::Ref(7), 9_999));
            let bytes = document(children);
            let start = std::time::Instant::now();
            let result = crate::read(&bytes, Limits::default());
            assert!(matches!(result, Err(Error::Limit(_))), "{field:?}: {:?}", result.as_ref().err());
            assert!(start.elapsed().as_secs() < 10, "shared null array traversal: {field:?}");
        }
    }

    #[test]
    fn shared_table_cell_formats_exhaust_the_document_work_budget() {
        // A 1 x 1 table without text: each grid axis is an f64 array holding its two bounds.
        let axis = || {
            let mut bounds = vec![0x8a];
            bounds.extend(tag(b"Posn").0.to_le_bytes());
            bounds.extend(2u32.to_le_bytes());
            bounds.extend([0f64, 20.].iter().flat_map(|v| v.to_le_bytes()));
            F::Obj(tag(b"TPos"), vec![(tag(b"Posn"), F::Raw(bounds))])
        };
        let format = F::Obj(tag(b"TFmt"), vec![(tag(b"Clls"), F::Shared(vec![F::Null; 1_000_000]))]);
        let grid = F::Obj(tag(b"Tabl"), vec![(tag(b"CPos"), axis()), (tag(b"RPos"), axis()), (tag(b"TFmt"), format)]);
        let story = F::Obj(tag(b"StSt"), vec![(tag(b"Blok"), F::Objs(tag(b"Blok"), vec![]))]);
        let fields = vec![(tag(b"TxtH"), F::Obj(tag(b"TxtH"), vec![(tag(b"Tabl"), grid)])), (tag(b"StSt"), story)];
        let mut children = vec![F::Def(7, vec![tag(b"TxtT")], fields)];
        children.extend(std::iter::repeat_n(F::Ref(7), 8));
        let result = crate::read(&document(children), Limits::default());
        assert!(matches!(result, Err(Error::Limit("array traversal slots"))), "{:?}", result.as_ref().err());
    }

    #[test]
    fn shared_raster_states_exhaust_the_document_work_budget() {
        for columns in [1, 1_000_000] {
            let bitmap = F::Obj(
                tag(b"DyBm"),
                vec![
                    (tag(b"BmpW"), F::U32(1)),
                    (tag(b"BmpH"), F::U32(1)),
                    (tag(b"Frmt"), F::Enum(6, 0)),
                    (tag(b"Sta1"), F::U8s(vec![0; 1_000_000])),
                    (tag(b"TWi1"), F::U32(columns)),
                    (tag(b"THi1"), F::U32(1)),
                ],
            );
            let mut children = vec![F::Def(7, vec![tag(b"Rstr")], vec![(tag(b"Bitm"), bitmap)])];
            children.extend(std::iter::repeat_n(F::Ref(7), 9_999));
            let bytes = document(children);
            let start = std::time::Instant::now();
            let result = crate::read(&bytes, Limits::default());
            assert!(matches!(result, Err(Error::Limit(_))), "shared states with {columns} columns: {:?}", result.as_ref().err());
            assert!(start.elapsed().as_secs() < 10, "shared raster traversal took {:?}", start.elapsed());
        }
    }

    #[test]
    fn pixel_plane_scans_spend_the_document_work_budget() {
        // Each decode pays for the state array twice before the plane walk, so three decodes cost
        // 6 million slots and stay under the 8 million budget unless the walk pays as well.
        let bitmap = F::Obj(
            tag(b"DyBm"),
            vec![
                (tag(b"BmpW"), F::U32(1)),
                (tag(b"BmpH"), F::U32(1)),
                (tag(b"Frmt"), F::Enum(6, 0)),
                (tag(b"Sta1"), F::U8s(vec![0; 1_000_000])),
                (tag(b"TWi1"), F::U32(1_000_000)),
                (tag(b"THi1"), F::U32(1)),
            ],
        );
        let mut children = vec![F::Def(7, vec![tag(b"Rstr")], vec![(tag(b"Bitm"), bitmap)])];
        children.extend(std::iter::repeat_n(F::Ref(7), 2));
        let result = crate::read(&document(children), Limits::default());
        assert!(matches!(result, Err(Error::Limit("array traversal slots"))), "{:?}", result.as_ref().err());
    }

    #[test]
    fn shared_gradient_arrays_exhaust_the_document_work_budget() {
        let gradient = F::Obj(tag(b"FilG"), vec![(tag(b"Grad"), F::Obj(tag(b"Grad"), vec![(tag(b"Cols"), F::Shared(vec![F::Null; 1_000_000]))]))]);
        let fields = vec![(tag(b"Shpe"), F::Obj(tag(b"ShNR"), vec![])), (tag(b"ShpB"), F::F64s(vec![0., 0., 20., 20.])), (tag(b"BFil"), gradient)];
        let mut children = vec![F::Def(7, vec![tag(b"ShpN")], fields)];
        children.extend(std::iter::repeat_n(F::Ref(7), 8));
        let result = crate::read(&document(children), Limits::default());
        assert!(matches!(result, Err(Error::Limit("array traversal slots"))), "{:?}", result.as_ref().err());
    }

    /// Positional CnrD contains a byte, an i32 array and an f64 array, here followed by `padding`
    /// unused byte fields.
    fn live_corners(count: u32, padding: usize) -> F {
        let mut corners = vec![0x30];
        corners.extend(tag(b"CnrD").0.to_le_bytes());
        corners.extend([0x01, 0, 0x87]);
        corners.extend(count.to_le_bytes());
        for i in 0..count {
            corners.extend(i.to_le_bytes());
        }
        corners.push(0x8a);
        corners.extend(count.to_le_bytes());
        for _ in 0..count {
            corners.extend(1f64.to_le_bytes());
        }
        for _ in 0..padding {
            corners.extend([0x01, 0]);
        }
        corners.push(0);
        F::Raw(corners)
    }

    #[test]
    fn shared_live_corner_arrays_spend_the_geometry_work_limit() {
        let data = F::Pos(vec![F::U8(0), F::U32(1), F::Bool(false), F::Records(18, vec![vec![0; 18]; 2])]);
        let curve =
            F::Def(7, vec![tag(b"PCrv")], vec![(tag(b"Crvs"), F::Obj(tag(b"PCvD"), vec![(tag(b"Data"), data), (tag(b"CnrD"), live_corners(1000, 0))]))]);
        let bytes = document(vec![curve, F::Ref(7)]);
        let result = crate::read(&bytes, Limits { max_segments: 1500, ..Limits::default() });
        assert!(matches!(result, Err(Error::Limit("compound outlines exceeding the geometry work limit"))), "{:?}", result.as_ref().err());
    }

    #[test]
    fn corner_data_of_a_shared_curve_is_not_copied_for_every_occurrence() {
        // A closed square. Only the index and radius lists of its corner data are read, never the
        // fields after them (here a million).
        let curve = |corners: u32, padding: usize| {
            let record = |x: f64, y: f64| [x.to_le_bytes(), y.to_le_bytes()].concat().into_iter().chain([0, 0]).collect::<Vec<u8>>();
            let records = vec![record(0., 0.), record(10., 0.), record(10., 10.), record(0., 10.), record(0., 0.)];
            let data = F::Pos(vec![F::U8(0), F::U32(1), F::Bool(true), F::Records(18, records)]);
            let fields = vec![(tag(b"Data"), data), (tag(b"CnrD"), live_corners(corners, padding))];
            F::Def(7, vec![tag(b"PCrv")], vec![(tag(b"Crvs"), F::Obj(tag(b"PCvD"), fields))])
        };
        let paths = |children: Vec<F>| -> Vec<crate::model::Path> {
            let doc = crate::read(&document(children), Limits::default()).unwrap();
            let path = |node: &crate::model::Node| match &node.kind {
                crate::model::Kind::Shape { path, .. } => path.clone(),
                kind => panic!("expected a curve, got {kind:?}"),
            };
            doc.spreads[0].nodes.iter().map(path).collect()
        };
        let rounded = paths(vec![curve(5, 0)]).remove(0);
        assert_ne!(rounded, paths(vec![curve(0, 0)]).remove(0), "the corners are rounded");
        let mut children = vec![curve(5, 1 << 20)];
        children.extend(std::iter::repeat_n(F::Ref(7), 49_999));
        let start = std::time::Instant::now();
        let copies = paths(children);
        assert_eq!(copies.len(), 50_000);
        assert!(copies.iter().all(|path| *path == rounded));
        assert!(start.elapsed().as_secs() < 10, "shared corner data took {:?}", start.elapsed());
    }

    #[test]
    fn a_shared_text_frame_with_a_long_column_list_is_not_rescanned_for_every_occurrence() {
        // A frame text with no story blocks whose column list is a million null slots: counting
        // the slots is enough.
        let frame = F::Obj(tag(b"FrTx"), vec![(tag(b"FrmB"), F::F64s(vec![0., 0., 100., 50.])), (tag(b"ColW"), F::Shared(vec![F::Null; 1_000_000]))]);
        let story = F::Obj(tag(b"StSt"), vec![(tag(b"Blok"), F::Objs(tag(b"Blok"), vec![]))]);
        let mut children = vec![F::Def(7, vec![tag(b"TxtF")], vec![(tag(b"TxtH"), frame), (tag(b"StSt"), story)])];
        children.extend(std::iter::repeat_n(F::Ref(7), 49_999));
        let bytes = document(children);
        let start = std::time::Instant::now();
        let doc = crate::read(&bytes, Limits::default()).unwrap();
        assert_eq!(doc.spreads[0].nodes.iter().filter(|n| matches!(n.kind, crate::model::Kind::Text(_))).count(), 50_000);
        assert!(doc.warnings.iter().any(|w| w.contains("several columns")), "{:?}", doc.warnings);
        assert!(start.elapsed().as_secs() < 10, "shared column list took {:?}", start.elapsed());
    }

    #[test]
    fn compound_nesting_error_does_not_claim_a_fixed_depth() {
        // Native import caps nesting at 100 levels, below the outline reader's own 128.
        let chain = (1..=101u32).map(|id| {
            let operands = if id == 1 { Vec::new() } else { vec![F::Ref(id - 1)] };
            F::Def(id, vec![tag(b"Comp")], vec![(tag(b"Chld"), F::Shared(operands))])
        });
        let result = crate::read(&document(chain.collect()), Limits { max_depth: 100, ..Limits::default() });
        assert!(matches!(result, Err(Error::Limit("compound outlines nested too deeply"))), "{:?}", result.as_ref().err());
    }

    #[test]
    fn zero_width_records_are_rejected_before_expansion() {
        let bytes = synth::stream(&[(tag(b"Data"), F::Records(0, vec![Vec::new(); 1024]))]);
        assert_eq!(crate::stream::parse(&bytes).unwrap_err(), Error::Malformed("array longer than its data"));
    }

    #[test]
    fn shared_object_field_lookup_keeps_first_match_without_repeated_scans() {
        let mut fields = vec![(tag(b"Fill"), F::U8(0)); 1_000_000];
        fields.extend([(tag(b"Desc"), F::Str("first".into())), (tag(b"Desc"), F::Str("last".into()))]);
        let bytes = synth::stream(&[(tag(b"Item"), F::Def(7, vec![tag(b"Node")], fields)), (tag(b"Refs"), F::Shared(vec![F::Ref(7); 10_000]))]);
        let stream = crate::stream::parse(&bytes).unwrap();
        let start = std::time::Instant::now();
        for id in stream.objs(stream.root, b"Refs") {
            assert_eq!(stream.str(id, b"Desc"), Some("first"));
            assert_eq!(stream.object(id).unwrap().get_last(tag(b"Desc")), Some(&crate::stream::Value::Str("last".into())));
            assert_eq!(stream.field(id, b"Miss"), None);
        }
        assert!(start.elapsed().as_secs() < 10, "shared field lookup took {:?}", start.elapsed());
    }

    #[test]
    fn a_large_live_corner_curve_imports_with_its_last_anchor_intact() {
        let count = 200_000u32;
        let records = (0..count)
            .map(|i| {
                let mut record = f64::from(i).to_le_bytes().to_vec();
                record.extend(0f64.to_le_bytes());
                record.extend([0, 0]);
                record
            })
            .collect();
        let bytes = document(vec![F::Def(
            7,
            vec![tag(b"PCrv")],
            vec![(
                tag(b"Crvs"),
                F::Obj(
                    tag(b"PCvD"),
                    vec![(tag(b"Data"), F::Pos(vec![F::U8(0), F::U32(1), F::Bool(false), F::Records(18, records)])), (tag(b"CnrD"), live_corners(count, 0))],
                ),
            )],
        )]);
        let start = std::time::Instant::now();
        let doc = crate::read(&bytes, Limits::default()).unwrap();
        let crate::model::Kind::Shape { path, .. } = &doc.spreads[0].nodes[0].kind else { panic!("curve") };
        assert_eq!(path.subpaths.len(), 1);
        assert_eq!(path.subpaths[0].segments.last().unwrap()[2], crate::model::Point { x: f64::from(count - 1), y: 0. });
        assert!(start.elapsed().as_secs() < 10, "curve import took {:?}", start.elapsed());
    }

    #[test]
    fn none_strokes_are_absent_and_oversized_dash_patterns_are_solid() {
        let pen = F::Obj(tag(b"FilS"), vec![(tag(b"Colr"), F::Obj(tag(b"GRAY"), vec![(tag(b"_col"), F::F64s(vec![0., 1.]))]))]);
        for (style, count) in [(0, 0), (2, 65), (2, 64)] {
            let mut data = 4f64.to_le_bytes().to_vec();
            data.extend([0, 0, style]);
            let mut pattern = vec![0x8a];
            pattern.extend(tag(b"Patn").0.to_le_bytes());
            pattern.extend((count as u32).to_le_bytes());
            for _ in 0..count {
                pattern.extend(1f64.to_le_bytes());
            }
            let bytes = document(vec![F::Obj(
                tag(b"ShpN"),
                vec![
                    (tag(b"Shpe"), F::Obj(tag(b"ShNR"), vec![])),
                    (tag(b"ShpB"), F::F64s(vec![0., 0., 20., 20.])),
                    (tag(b"PFil"), pen.clone()),
                    (tag(b"LSty"), F::Obj(tag(b"LSty"), vec![(tag(b"Wght"), F::F64(1.)), (tag(b"Data"), F::Struct(data)), (tag(b"Patn"), F::Raw(pattern))])),
                ],
            )]);
            let doc = crate::read(&bytes, Limits::default()).unwrap();
            let crate::model::Kind::Shape { strokes, .. } = &doc.spreads[0].nodes[0].kind else { panic!("shape") };
            if style == 0 {
                assert!(strokes.is_empty(), "None-style stroke became an outline");
            } else if count > 64 {
                assert!(strokes[0].dash.is_none());
                assert!(doc.warnings.iter().any(|w| w.contains("64")));
            } else {
                assert_eq!(strokes[0].dash.as_ref().unwrap().0, vec![1.; 64]);
            }
        }
    }

    /// An artboard whose outline cannot be read is clipped to its rectangle; the warning says
    /// whether it was a curve (an artboard converted to curves) or a shape.
    #[test]
    fn unreadable_artboard_outlines_warn_by_kind() {
        for (class, warning) in [
            (b"PCrv", "a converted artboard outline could not be read (clipped to its rectangle)"),
            (b"ShpN", "an artboard whose outline could not be read (clipped to its rectangle)"),
        ] {
            let bytes = document(vec![F::Obj(tag(class), vec![(tag(b"ABEn"), F::Bool(true)), (tag(b"ShpB"), F::F64s(vec![0., 0., 20., 20.]))])]);
            let doc = crate::read(&bytes, Limits::default()).unwrap();
            assert!(matches!(doc.spreads[0].nodes[0].kind, crate::model::Kind::Artboard { .. }));
            assert!(doc.warnings.iter().any(|w| w.contains(warning)), "{:?}", doc.warnings);
        }
    }
}

mod embedded {
    use crate::container::Archive;
    use crate::synth::{self, F, Method, tag};
    use crate::{Error, Limits};

    fn document(children: Vec<F>, entries: &[(&str, &[u8], Method)]) -> Vec<u8> {
        let data = synth::stream(&[(
            tag(b"DocR"),
            F::Obj(tag(b"DocN"), vec![(tag(b"Chld"), F::Objs(tag(b"Sprd"), vec![vec![(tag(b"Chld"), F::Shared(children))]]))]),
        )]);
        let mut all = vec![("doc.dat", data.as_slice(), Method::Zlib)];
        all.extend_from_slice(entries);
        synth::container(&all, None)
    }

    /// An outer document whose only node embeds `inner`, a whole nested Affinity file.
    fn embedding(inner: &[u8]) -> Vec<u8> {
        let mut data = b"EmDc\0\0\0\0".to_vec();
        data.extend(inner);
        let content = F::Obj(tag(b"EmCn"), vec![(tag(b"EmbC"), F::Entry("inner".into()))]);
        let node = F::Def(1000, vec![tag(b"EmbN")], vec![(tag(b"Bitm"), F::Obj(tag(b"EmBm"), vec![(tag(b"EmCn"), content)]))]);
        document(vec![node], &[("inner", &data, Method::Stored)])
    }

    #[test]
    fn damaged_nested_archive_data_fails_the_import() {
        let inner = document(vec![], &[]);
        // The first entry's data block starts after the 72-byte header; its table record
        // follows the 59-byte table header at `fat`.
        let fat = u64::from_le_bytes(inner[16..24].try_into().unwrap()) as usize;
        let record = fat + 59;
        let mut checksum = inner.clone();
        checksum[record + 29] ^= 1;
        let mut size = inner.clone();
        size[record + 13..record + 21].copy_from_slice(&1u64.to_le_bytes());
        let mut compressed = inner.clone();
        compressed[76] = 0;
        let mut no_block = inner.clone();
        no_block[72..76].copy_from_slice(b"#Bad");
        for (damaged, reason) in [
            (checksum, "archive entry checksum mismatch"),
            (size, "archive entry size mismatch"),
            (compressed, "corrupt compressed entry"),
            (no_block, "archive entry has no data block"),
        ] {
            let mut archive = Archive::open(&damaged, Limits::default()).unwrap();
            assert_eq!(archive.read("doc.dat").unwrap_err(), Error::Malformed(reason));
            assert_eq!(crate::read(&embedding(&damaged), Limits::default()).err(), Some(Error::Malformed(reason)));
        }
    }

    #[test]
    fn a_nested_document_without_pages_is_left_out_with_a_warning() {
        let pageless = synth::stream(&[(tag(b"DocR"), F::Obj(tag(b"DocN"), vec![]))]);
        let inner = synth::container(&[("doc.dat", &pageless, Method::Zlib)], None);
        let doc = crate::read(&embedding(&inner), Limits::default()).unwrap();
        assert!(matches!(doc.spreads[0].nodes[0].kind, crate::model::Kind::Unsupported));
        assert!(doc.warnings.iter().any(|w| w.contains("could not be read") && w.contains("document has no pages")));
    }
}

#[test]
fn shared_class_chain_limit_includes_the_final_class() {
    use crate::synth::{self, F, tag};
    let fields = vec![(tag(b"test"), F::Def(42, vec![tag(b"Test"); 65], vec![]))];
    assert!(matches!(
        crate::stream::parse_with(&synth::stream(&fields), crate::Limits::default(), None),
        Err(crate::Error::Limit("object class chain too long"))
    ));
}
