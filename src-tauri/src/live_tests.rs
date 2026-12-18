//! Live tests against the real sites (network required, so `#[ignore]`d).
//! Run with `cargo test -- --ignored --nocapture`.

mod api {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::{kemono, onlyhaven, CreatorQuery, PostQuery, SiteId};

    fn http() -> Http {
        let path = std::env::temp_dir().join(format!("stashddl-test-{}.db", std::process::id()));
        Http::new(Db::open(&path).unwrap()).unwrap()
    }

    /// One page of cum.st's "recently updated" creators with content.
    #[tokio::test]
    #[ignore]
    async fn cumst_updated_creators_page() {
        let http = http();
        let (items, total) = onlyhaven::updated_creators(&http, SiteId::Cumst, 0).await.unwrap();
        println!("total {total:?}, first {:?}", items.first().map(|c| (&c.name, c.updated)));
        assert_eq!(items.len(), 50);
        assert!(total.unwrap_or(0) > 1000);
        assert!(items.windows(2).all(|w| w[0].updated >= w[1].updated - 3600));
    }

    /// Opt-in smoke test against a known safe public test file, using a
    /// Premium token from the local environment. Never prints either.
    #[tokio::test]
    #[ignore]
    async fn gofile_links() {
        let http = http();
        let token = std::env::var("STASHDDL_TEST_GOFILE_TOKEN").expect("provide a Premium API token");
        let link = std::env::var("STASHDDL_TEST_GOFILE_LINK").expect("provide a safe test-file link");
        crate::external::gofile_login(&http, &token).await.unwrap();
        http.set_host_session(crate::external::GOFILE, Some(token));
        let files = crate::external::list(&http, &link, &[]).await.unwrap();
        assert!(!files.is_empty());
        let src = crate::external::source(&http, &files[0].url).await.unwrap();
        let response = src.request(&http, 0).header("Range", "bytes=0-0").send().await.unwrap();
        assert!(response.status().is_success(), "HTTP {}", response.status());
    }

    /// A passworded Catbox Cloud pack: listed with the post's password, and
    /// a file's download link answers (from the same address).
    #[tokio::test]
    #[ignore]
    async fn catboxcloud_pack() {
        let http = http();
        let link = std::env::var("STASHDDL_TEST_CATBOX_LINK").expect("set STASHDDL_TEST_CATBOX_LINK");
        let password = std::env::var("STASHDDL_TEST_CATBOX_PASSWORD")
            .expect("set STASHDDL_TEST_CATBOX_PASSWORD");
        assert!(crate::external::list(&http, &link, &[]).await.is_err());
        let files = crate::external::list(&http, &link, &["wrong".into(), password])
            .await
            .unwrap();
        println!("{files:?}");
        assert_eq!(files.len(), 2);
        let src = crate::external::source(&http, &files[0].url).await.unwrap();
        let mut req = http.client().get(&src.url).header("Range", "bytes=0-99");
        for (k, v) in &src.headers {
            req = req.header(*k, v);
        }
        let r = req.send().await.unwrap();
        println!("{} {:?}", r.status(), r.headers().get("content-range"));
    }

    #[tokio::test]
    #[ignore]
    async fn kemono_family() {
        let http = http();
        for site in [SiteId::Kemono, SiteId::Coomer] {
            let feed = kemono::posts(&http, site, &PostQuery::default())
                .await
                .unwrap();
            assert!(!feed.items.is_empty(), "{site:?} feed empty");
            let p = &feed.items[0];
            println!(
                "{site:?}: {} posts, first {} by {} ({} files)",
                feed.items.len(),
                p.id,
                p.creator_id,
                p.files.len()
            );
            let c = kemono::profile(&http, site, &p.service, &p.creator_id)
                .await
                .unwrap();
            println!("  creator {} ({:?} posts)", c.name, c.post_count);
            let posts = kemono::creator_posts(
                &http,
                site,
                &p.service,
                &p.creator_id,
                &PostQuery::default(),
                None,
            )
            .await
            .unwrap();
            assert!(!posts.items.is_empty());
            let d = kemono::post(&http, site, &p.service, &p.creator_id, &posts.items[0].id)
                .await
                .unwrap();
            assert!(d.is_detail);
            println!(
                "  detail '{}' published {} files {:?}",
                d.title,
                d.published,
                d.files.iter().map(|f| &f.url).collect::<Vec<_>>()
            );
            if let Some(f) = d.files.first() {
                let r = http
                    .client()
                    .get(&f.url)
                    .header("Range", "bytes=0-15")
                    .send()
                    .await
                    .unwrap();
                println!("  file GET -> {} ({:?})", r.status(), r.url().host_str());
                assert!(r.status().is_success());
            }
        }
    }

    #[tokio::test]
    #[ignore]
    async fn onlyhaven() {
        let http = http();
        let site = SiteId::Cumst;
        let cs = onlyhaven::search_creators(
            &http,
            site,
            &CreatorQuery {
                q: Some("jade".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        println!("cumst creators matching 'jade': {:?}", cs.total);
        let c = &cs.items[0];
        let prof = onlyhaven::profile(&http, site, &c.service, &c.id)
            .await
            .unwrap();
        println!("  {} ({})", prof.name, prof.service);
        let posts =
            onlyhaven::creator_posts(&http, site, &c.service, &c.id, &PostQuery::default(), None)
                .await
                .unwrap();
        println!(
            "  {} posts on page, total {:?}",
            posts.items.len(),
            posts.total
        );
        let first = posts.items.iter().find(|p| !p.files.is_empty()).unwrap();
        let d = onlyhaven::post(&http, site, &c.service, &c.id, &first.id)
            .await
            .unwrap();
        let f = &d.files[0];
        println!("  file {} -> {}", f.name, f.url);
        let r = http
            .client()
            .get(&f.url)
            .header("Range", "bytes=0-15")
            .send()
            .await
            .unwrap();
        println!("  file GET -> {}", r.status());
        let t = http
            .client()
            .get(f.thumb_url.as_ref().unwrap())
            .send()
            .await
            .unwrap();
        println!("  thumb GET -> {}", t.status());
    }
}

/// End-to-end check of the core: browse -> queue -> download -> follow/sync.
mod e2e {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{CreatorQuery, PostQuery, SiteId};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn e2e_cumst_download_and_follow() {
        let tmp = std::env::temp_dir().join(format!("stashddl-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("test.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());

        let site = SiteId::Cumst;
        let creators = core
            .search_creators(
                site,
                CreatorQuery {
                    q: Some("jade".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Find a post whose files are small enough for a quick test.
        let mut target = None;
        'outer: for c in creators.items.iter().take(5) {
            let posts = core
                .creator_posts(site, &c.service, &c.id, &PostQuery::default(), None)
                .await
                .unwrap();
            for p in posts.items {
                let size: i64 = p.files.iter().map(|f| f.size.unwrap_or(i64::MAX / 4)).sum();
                if !p.files.is_empty() && size < 15_000_000 {
                    target = Some((c.clone(), p));
                    break 'outer;
                }
            }
        }
        let (c, p) = target.expect("no small post found");
        println!(
            "downloading post {} of {} ({} files)",
            p.id,
            c.name,
            p.files.len()
        );
        let queued = core
            .download_post(site, &c.service, &c.id, &p.id)
            .await
            .unwrap();
        assert_eq!(queued, p.files.len());

        let start = Instant::now();
        loop {
            let s = crate::download::summary(&core).unwrap();
            if s.queued + s.active == 0 {
                println!("summary: {s:?}");
                assert_eq!(s.done as usize, queued, "not all files finished: {s:?}");
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(180),
                "timed out: {s:?}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        for row in crate::download::list(&core, None, 50, 0).unwrap() {
            let len = std::fs::metadata(&row.dest).unwrap().len();
            println!("  {} ({len} bytes)", row.dest);
            assert_eq!(Some(len as i64), row.total_bytes);
        }
        let meta = std::fs::read_dir(
            std::path::Path::new(&crate::download::list(&core, None, 1, 0).unwrap()[0].dest)
                .parent()
                .unwrap(),
        )
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name() == "post.json");
        assert!(meta, "post.json missing");

        // Local playback server: full file, a byte range, and the token check.
        let bases = crate::media::start(core.clone()).await.unwrap();
        let base = bases.last().unwrap().clone();
        let row = &crate::download::list(&core, None, 1, 0).unwrap()[0];
        let lib_id = row.library_id.expect("finished file is in the library");
        let bytes = std::fs::read(&row.dest).unwrap();
        let client = reqwest::Client::new();
        let full = client.get(format!("{base}/{lib_id}")).send().await.unwrap();
        assert_eq!(full.status(), 200);
        assert_eq!(full.bytes().await.unwrap().len(), bytes.len());
        let part = client
            .get(format!("{base}/{lib_id}"))
            .header("Range", "bytes=100-199")
            .send()
            .await
            .unwrap();
        assert_eq!(part.status(), 206);
        assert_eq!(
            part.headers()["content-range"].to_str().unwrap(),
            format!("bytes 100-199/{}", bytes.len())
        );
        assert_eq!(&part.bytes().await.unwrap()[..], &bytes[100..200]);
        let port_base = base.rsplit_once('/').unwrap().0;
        let bad = client
            .get(format!("{port_base}/wrongtoken/{lib_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 404);
        println!("media server ok: {base}");

        // Re-queueing the same post is a no-op.
        assert_eq!(
            core.download_post(site, &c.service, &c.id, &p.id)
                .await
                .unwrap(),
            0
        );

        // Follow without backfill, then sync: nothing new should be queued.
        core.subscribe(site, &c.service, &c.id, false, true)
            .await
            .unwrap();
        let start = Instant::now();
        while core.subscriptions().unwrap()[0].last_checked == 0 {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "baseline never finished"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let new = core
            .sync_subscription(site, &c.service, &c.id)
            .await
            .unwrap();
        println!("sync after baseline: {new} new posts");
        assert_eq!(new, 0);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn e2e_kemono_index_search() {
        let tmp = std::env::temp_dir().join(format!("stashddl-e2e-idx-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("test.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        for site in [SiteId::Kemono, SiteId::Coomer] {
            let t = Instant::now();
            let n = core.refresh_index(site).await.unwrap();
            println!("{site:?}: indexed {n} creators in {:?}", t.elapsed());
            for q in ["rehab", "ab", "", "studio"] {
                let t = Instant::now();
                let page = core
                    .search_creators(
                        site,
                        CreatorQuery {
                            q: Some(q.into()),
                            limit: 60,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                println!(
                    "  search {q:?}: {:?} matches in {:?}, first: {:?}",
                    page.total,
                    t.elapsed(),
                    page.items.first().map(|c| &c.name)
                );
            }
        }
        let t = Instant::now();
        let n = core.refresh_index(SiteId::Kemono).await.unwrap();
        println!("re-index (upsert) of {n} in {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod cumst_images {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::{onlyhaven, CreatorQuery, SiteId};

    #[tokio::test]
    #[ignore]
    async fn cumst_creator_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let page = onlyhaven::search_creators(&http, SiteId::Cumst, &CreatorQuery::default())
            .await
            .unwrap();
        let c = &page.items[0];
        println!(
            "{} avatar={:?} banner={:?}",
            c.name, c.avatar_url, c.banner_url
        );
        for u in [
            c.avatar_url.as_ref().unwrap(),
            c.banner_url.as_ref().unwrap(),
        ] {
            let r = http.client().get(u).send().await.unwrap();
            println!(
                "  {} -> {} {:?}",
                u,
                r.status(),
                r.headers().get("content-type")
            );
            assert!(r.status().is_success());
        }
    }
}

mod kemono_outage {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::SiteId;

    /// Run where Kemono's nX file servers are unreachable: the download must
    /// try every mirror, then stay queued (not failed) with a clear message.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn kemono_outage_keeps_queued() {
        let tmp = std::env::temp_dir().join(format!("stashddl-outage-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());
        let n = core
            .download_post(SiteId::Kemono, "patreon", "90822862", "147648418")
            .await
            .unwrap();
        assert!(n > 0);
        let start = Instant::now();
        loop {
            let rows = crate::download::list(&core, None, 10, 0).unwrap();
            if rows.iter().all(|r| r.attempts >= 1 && r.status == "queued") {
                for r in &rows {
                    println!("{} -> {} / {:?}", r.name, r.status, r.error);
                    assert!(r
                        .error
                        .as_deref()
                        .unwrap_or("")
                        .contains("Retrying automatically"));
                }
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(240), "{rows:?}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(crate::download::clear_all(&core).unwrap(), n);
        assert!(crate::download::list(&core, None, 10, 0)
            .unwrap()
            .is_empty());
    }
}

mod blacklist_paging {
    use std::collections::HashSet;
    use std::sync::Arc;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{CreatorQuery, SiteId};

    /// Blacklisting a creator on page 1 must not make page 2 repeat anyone.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn blacklist_does_not_duplicate_across_pages() {
        let tmp = std::env::temp_dir().join(format!("stashddl-blp-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let site = SiteId::Cumst;
        let q = |offset| CreatorQuery {
            offset,
            limit: 50,
            ..Default::default()
        };

        let p1 = core.search_creators(site, q(0)).await.unwrap();
        let victim = p1.items[3].clone();
        core.blacklist_add(site, &victim.service, &victim.id)
            .await
            .unwrap();

        let p1 = core.search_creators(site, q(0)).await.unwrap();
        assert!(
            p1.items.iter().all(|c| c.id != victim.id),
            "blacklisted creator still listed"
        );
        println!(
            "page 1: {} items, next_offset {} (old logic would use {})",
            p1.items.len(),
            p1.next_offset,
            p1.offset + p1.items.len() as i64
        );
        let p2 = core.search_creators(site, q(p1.next_offset)).await.unwrap();
        let ids: HashSet<_> = p1.items.iter().map(|c| (&c.service, &c.id)).collect();
        let dups: Vec<_> = p2
            .items
            .iter()
            .filter(|c| ids.contains(&(&c.service, &c.id)))
            .map(|c| &c.name)
            .collect();
        assert!(dups.is_empty(), "duplicates across pages: {dups:?}");

        let old = core
            .search_creators(site, q(p1.offset + p1.items.len() as i64))
            .await
            .unwrap();
        let old_dups = old
            .items
            .iter()
            .filter(|c| ids.contains(&(&c.service, &c.id)))
            .count();
        println!("with the old offset, page 2 would repeat {old_dups} creator(s)");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod pawchive {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{kemono, CreatorQuery, SiteId};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn pawchive_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("stashddl-paw-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http.clone(),
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());
        let site = SiteId::Pawchive;

        let t = Instant::now();
        let n = core.refresh_index(site).await.unwrap();
        println!("indexed {n} creators in {:?}", t.elapsed());
        let found = core
            .search_creators(
                site,
                CreatorQuery {
                    q: Some("bokaba".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        println!(
            "search 'bokaba': {:?} -> {:?}",
            found.total,
            found.items.first().map(|c| (&c.name, &c.avatar_url))
        );
        let avatar = found.items[0].avatar_url.clone().unwrap();
        assert_eq!(
            http.client().get(&avatar).send().await.unwrap().status(),
            200,
            "{avatar}"
        );

        // A post with normal stored files.
        let p = core
            .post(site, "patreon", "48046", "177041497")
            .await
            .unwrap();
        println!(
            "normal post: {} files: {:?}",
            p.files.len(),
            p.files.iter().map(|f| &f.url).collect::<Vec<_>>()
        );
        assert!(p.files.iter().all(|f| f.url.contains(".pawchive.pw/data/")));
        let thumb = p.files[0].thumb_url.clone().unwrap();
        assert_eq!(
            http.client().get(&thumb).send().await.unwrap().status(),
            200,
            "{thumb}"
        );
        let queued = core
            .download_post(site, "patreon", "48046", "177041497")
            .await
            .unwrap();
        let t = Instant::now();
        loop {
            let s = crate::download::summary(&core).unwrap();
            if s.queued + s.active == 0 {
                println!("{s:?}");
                assert_eq!(s.done as usize, queued);
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(120), "{s:?}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let st = core
            .post_download_states(site, "patreon", "48046", &["177041497".into()])
            .unwrap();
        assert_eq!(st[0].state, "complete");
        let stats = core.creator_stats(site, "patreon", "48046").unwrap();
        println!("stats: {stats:?}");
        assert_eq!((stats.files_on_disk, stats.complete_posts), (3, 1));
        assert!(stats.disk_bytes > 0 && stats.images >= 3);

        // In the list, a post whose only file is deferred (no link yet) must
        // still count as having media, not as text-only.
        let list = kemono::creator_posts(
            &http,
            site,
            "patreon",
            "55678410",
            &Default::default(),
            None,
        )
        .await
        .unwrap();
        let lp = list
            .items
            .iter()
            .find(|p| p.id == "177042915")
            .expect("post in list");
        println!(
            "list view of deferred post: files {} unlisted {} cover {:?}",
            lp.files.len(),
            lp.unlisted_files,
            lp.cover_url.is_some()
        );
        assert!(lp.unlisted_files >= 1 || !lp.files.is_empty());

        // A deferred file: signed link from the detail.
        let d = kemono::post_with_ttl(&http, site, "patreon", "55678410", "177042915", None)
            .await
            .unwrap();
        println!(
            "deferred post files: {:?} cover {:?}",
            d.files
                .iter()
                .map(|f| (&f.name, &f.url))
                .collect::<Vec<_>>(),
            d.cover_url
        );
        let f = d
            .files
            .iter()
            .find(|f| f.url.contains("t1.pawchive.pw"))
            .expect("deferred file");
        let r = http.dl_client().get(&f.url).send().await.unwrap();
        println!(
            "deferred GET -> {} {:?} bytes",
            r.status(),
            r.content_length()
        );
        assert!(r.status().is_success());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod health_check {
    use std::sync::Arc;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::SiteId;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn check_all_sites() {
        let tmp = std::env::temp_dir().join(format!("stashddl-health-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let checks = futures_util::future::join_all(
            SiteId::ALL
                .iter()
                .map(|s| crate::health::check_site(&core, *s)),
        )
        .await;
        for c in checks {
            println!("{:?}: {}", c.site, if c.ok { "OK" } else { "PROBLEM" });
            for s in c.steps {
                println!(
                    "   {} {:<14} {:>6} ms  {}",
                    if s.ok { "✓" } else { "✗" },
                    s.name,
                    s.ms,
                    s.detail
                );
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod cumst_variants {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::{onlyhaven, SiteId};

    #[tokio::test]
    #[ignore]
    async fn cumst_alternates_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let p = onlyhaven::post(
            &http,
            SiteId::Cumst,
            "fansly",
            "955104327993667586",
            "984538492044328960",
        )
        .await
        .unwrap();
        let f = &p.files[0];
        println!("{} -> {}", f.name, f.url);
        for a in &f.alternates {
            let r = http
                .dl_client()
                .get(&a.url)
                .header("Range", "bytes=0-99")
                .send()
                .await
                .unwrap();
            println!(
                "  alternate {} ({:?} bytes) -> {}",
                a.label,
                a.size,
                r.status()
            );
            assert!(r.status().is_success());
        }
        assert_eq!(
            f.alternates
                .iter()
                .map(|a| a.label.as_str())
                .collect::<Vec<_>>(),
            ["720p", "240p"]
        );
    }
}

mod cumst_dms {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{PostQuery, SiteId};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn cumst_dms_list_detail_download() {
        let tmp = std::env::temp_dir().join(format!("stashddl-dm-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());
        let (site, service) = (SiteId::Cumst, "onlyfans");

        // Find a creator with a small DM to download (global DM feed).
        let feed = core
            .posts(
                site,
                &PostQuery {
                    dms: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        println!("global DM feed: {} items", feed.items.len());
        assert!(feed.items.iter().all(|p| p.id.starts_with("dm-")));
        let small = feed
            .items
            .iter()
            .find(|p| {
                !p.files.is_empty()
                    && p.files
                        .iter()
                        .map(|f| f.size.unwrap_or(i64::MAX / 4))
                        .sum::<i64>()
                        < 15_000_000
            })
            .expect("a small DM in the feed")
            .clone();
        let cid = small.creator_id.clone();
        println!(
            "using DM {} of creator {} ({} files)",
            small.id,
            cid,
            small.files.len()
        );

        // Creator DM list and collect_posts include it.
        let dms = core
            .creator_posts(
                site,
                service,
                &cid,
                &PostQuery {
                    dms: true,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        println!("creator DMs: {:?} total", dms.total);
        assert!(dms.items.iter().any(|p| p.id == small.id));
        let all = core
            .collect_posts(site, service, &cid, false, |_| {})
            .await
            .unwrap();
        let n_dms = all.iter().filter(|p| p.id.starts_with("dm-")).count();
        println!("collect_posts: {} items, {} DMs", all.len(), n_dms);
        assert!(n_dms > 0);

        // Detail has a date and prefixed neighbours; site link uses /dm/.
        let d = core.post(site, service, &cid, &small.id).await.unwrap();
        println!(
            "detail: published {} prev {:?} next {:?}",
            d.published, d.prev_id, d.next_id
        );
        assert!(d.published > 0 && d.is_detail);
        assert!(d
            .prev_id
            .iter()
            .chain(d.next_id.iter())
            .all(|i| i.starts_with("dm-")));
        println!(
            "site url: {}",
            core.post_url(site, service, &cid, &small.id)
        );
        assert!(core
            .post_url(site, service, &cid, &small.id)
            .contains("/dm/"));

        // Download it.
        let n = core
            .download_post(site, service, &cid, &small.id)
            .await
            .unwrap();
        let t = Instant::now();
        loop {
            let s = crate::download::summary(&core).unwrap();
            if s.queued + s.active == 0 {
                assert_eq!(s.done as usize, n, "{s:?}");
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(120), "{s:?}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let row = &crate::download::list(&core, None, 1, 0).unwrap()[0];
        println!("saved: {}", row.dest);
        assert!(
            row.dest.contains("DM - ") || row.dest.contains("[dm-"),
            "{}",
            row.dest
        );
        let st = core
            .post_download_states(site, service, &cid, std::slice::from_ref(&small.id))
            .unwrap();
        assert_eq!(st[0].state, "complete");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod link_resolution {
    use std::sync::Arc;
    use std::time::Instant;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::SiteId;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn resolves_source_links() {
        let tmp = std::env::temp_dir().join(format!("stashddl-links-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));

        // The example: a Pawchive post linking to the creator's own Patreon post.
        let url = "https://www.patreon.com/dmitrys/posts/charlie-mirror-173428608";
        let t = core
            .resolve_link(SiteId::Pawchive, "9078764", url)
            .await
            .unwrap()
            .expect("resolved");
        println!("pawchive: {url} -> {t:?}");
        assert_eq!(
            (t.site, t.creator_id.as_str(), t.post_id.as_str()),
            (SiteId::Pawchive, "9078764", "173428608")
        );
        let start = Instant::now();
        let again = core
            .resolve_link(SiteId::Pawchive, "9078764", url)
            .await
            .unwrap();
        println!("cached lookup took {:?}", start.elapsed());
        assert_eq!(again.as_ref(), Some(&t));
        assert!(
            start.elapsed().as_millis() < 50,
            "second lookup should come from the cache"
        );

        // Kemono: a link to another creator's post, found via the lookup route.
        let t = core
            .resolve_link(
                SiteId::Kemono,
                "1",
                "https://www.patreon.com/posts/whatever-147648418",
            )
            .await
            .unwrap()
            .expect("resolved via lookup");
        println!("kemono lookup -> {t:?}");
        assert_eq!(t.creator_id, "90822862");

        // Not a post link / not archived.
        assert!(core
            .resolve_link(
                SiteId::Pawchive,
                "9078764",
                "https://www.patreon.com/dmitrys"
            )
            .await
            .unwrap()
            .is_none());
        assert!(core
            .resolve_link(
                SiteId::Pawchive,
                "9078764",
                "https://www.patreon.com/posts/x-999999999999"
            )
            .await
            .unwrap()
            .is_none());

        // cum.st: links the site resolved itself are cached when a post is read.
        let feed = core
            .posts(SiteId::Cumst, &Default::default())
            .await
            .unwrap();
        let mut checked = 0;
        for p in feed
            .items
            .iter()
            .filter(|p| p.text.contains("onlyfans.com/"))
            .take(10)
        {
            let d = core
                .post(SiteId::Cumst, &p.service, &p.creator_id, &p.id)
                .await
                .unwrap();
            if let Some(l) = d.links.iter().find(|l| l.resolved) {
                let t = core
                    .resolve_link(SiteId::Cumst, &p.creator_id, &l.url)
                    .await
                    .unwrap()
                    .expect("cached from cum.st");
                println!("cum.st {} -> {t:?}", l.url);
                assert_eq!(Some(t.post_id.clone()), l.post_id);
                checked += 1;
                break;
            }
        }
        println!("cum.st resolved links checked: {checked}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod devalue_live {
    /// cum.st's public list pages load in the browser, but every
    /// `__data.json` carries the server layout data in the same devalue
    /// encoding that the (server-loaded) bookmark pages use.
    #[tokio::test]
    #[ignore]
    async fn decodes_cumst_data_json() {
        let client = reqwest::Client::builder()
            .user_agent("StashDDL-test")
            .build()
            .unwrap();
        let body: serde_json::Value = client
            .get("https://cum.st/creators/__data.json")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let nodes = crate::devalue::sveltekit_nodes(&body);
        println!("layout node: {}", nodes[0]);
        assert!(nodes[0].get("user").is_some(), "layout data decoded");
        assert!(nodes[0]["banner"].is_object() || nodes[0]["banner"].is_null());
    }
}

mod logins {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::{kemono, onlyhaven, SiteId};

    /// Wrong credentials are rejected cleanly by each login path.
    #[tokio::test]
    #[ignore]
    async fn wrong_passwords_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        for site in [SiteId::Pawchive, SiteId::Kemono] {
            let e = kemono::login(&http, site, "zz_nobody_zz_stashddl", "wrong-password-123")
                .await
                .unwrap_err();
            println!("{site:?}: {e}");
        }
        let e = onlyhaven::login(
            &http,
            SiteId::Cumst,
            "zz_nobody_zz_stashddl",
            "wrong-password-123",
        )
        .await
        .unwrap_err();
        println!("Cumst: {e}");
        // Logged-out check reads the layout's user (null).
        assert!(!onlyhaven::logged_in(&http, SiteId::Cumst).await.unwrap());
    }
}

mod crosssite {
    use std::sync::Arc;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::SiteId;

    /// The same creator found on the other sites, every shared service.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn finds_the_same_creator_across_sites() {
        let tmp = std::env::temp_dir().join(format!("stashddl-cross-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        use SiteId::*;
        let cases: &[(SiteId, &str, &str, SiteId, Option<&str>)] = &[
            // Same IDs: Kemono <-> Pawchive (Patreon, Fanbox).
            (Pawchive, "patreon", "84167799", Kemono, Some("84167799")),
            (Kemono, "patreon", "84167799", Pawchive, Some("84167799")),
            (Pawchive, "fanbox", "1386751", Kemono, Some("1386751")),
            // Patreon by vanity name: user ID <-> campaign ID.
            (Pawchive, "patreon", "144649089", Cumst, Some("12940122")),
            (Cumst, "patreon", "12940122", Pawchive, Some("144649089")),
            (Cumst, "patreon", "364802", Pawchive, Some("3295915")),
            // Kemono calls EVILBAKA "ebaka": found through Pawchive's name.
            (Cumst, "patreon", "9728757", Kemono, Some("84167799")),
            // OnlyFans: Coomer's username <-> cum.st's number.
            (Coomer, "onlyfans", "belledelphine", Cumst, Some("39058172")),
            (Cumst, "onlyfans", "39058172", Coomer, Some("belledelphine")),
            // Fansly: same IDs.
            (
                Cumst,
                "fansly",
                "510884658381070336",
                Coomer,
                Some("510884658381070336"),
            ),
            // Not a shared service.
            (Kemono, "discord", "1", Cumst, None),
        ];
        for &(site, service, id, to, want) in cases {
            let got = core.counterpart(site, service, id, to).await.unwrap();
            println!(
                "{site:?} {service} {id} -> {to:?}: {:?}",
                got.as_ref().map(|c| (&c.id, &c.name))
            );
            assert_eq!(
                got.map(|c| c.id).as_deref(),
                want,
                "{site:?} {service} {id} -> {to:?}"
            );
        }
        // Cached both ways.
        let back = core
            .counterpart(Cumst, "patreon", "12940122", Pawchive)
            .await
            .unwrap();
        assert_eq!(back.unwrap().id, "144649089");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A file whose server is down comes from the same post on another site
    /// (by SHA-256), and the post then counts as downloaded on both sites.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn falls_back_to_another_site_and_shares_the_state() {
        use crate::sites::{MediaFile, MediaKind};
        let tmp = std::env::temp_dir().join(format!("stashddl-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());
        // Belle Delphine's OnlyFans post on Coomer, its file server "down".
        let sha = "7ab0ac72461470b87d63918e60073ea296e9f629cfa7b86480f0fa443ee0cc8a";
        let mut post = core
            .post(SiteId::Coomer, "onlyfans", "belledelphine", "1103388334")
            .await
            .unwrap();
        post.files = vec![MediaFile {
            url: format!("http://127.0.0.1:9/data/7a/b0/{sha}.jpg"),
            preview_only: false,
            alternates: vec![],
            name: "photo.jpg".into(),
            kind: MediaKind::Image,
            thumb_url: None,
            thumbhash: None,
            sha256: Some(sha.into()),
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        }];
        assert_eq!(core.enqueue_post(&post, "belledelphine", 0).unwrap(), 1);
        let t = std::time::Instant::now();
        loop {
            let row = &crate::download::list(&core, None, 5, 0).unwrap()[0];
            if row.status == "done" {
                let bytes = std::fs::read(&row.dest).unwrap();
                use sha2::Digest;
                assert_eq!(hex::encode(sha2::Sha256::digest(&bytes)), sha);
                break;
            }
            assert!(
                row.status != "failed" && t.elapsed().as_secs() < 90,
                "{row:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        // The same post on cum.st counts as downloaded (via Coomer)...
        let st = core
            .post_download_states(
                SiteId::Cumst,
                "onlyfans",
                "39058172",
                &["1103388334".to_string()],
            )
            .unwrap();
        println!("cum.st state: {st:?}");
        assert_eq!(st[0].via, Some(SiteId::Coomer));
        assert_eq!(st[0].state, "complete");
        // ...and queueing it there doesn't download that file again.
        let there = core
            .post(SiteId::Cumst, "onlyfans", "39058172", "1103388334")
            .await
            .unwrap();
        let added = core.enqueue_post(&there, "belledelphine", 0).unwrap();
        println!(
            "cum.st post has {} files, {added} queued",
            there.files.len()
        );
        assert_eq!(added, there.files.len() - 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// My creators get matched on the other sites in the background.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn links_my_creators() {
        use r2d2_sqlite::rusqlite::params;
        let tmp = std::env::temp_dir().join(format!("stashddl-linkmine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let conn = db.conn().unwrap();
        // Followed on Pawchive; downloaded from on cum.st.
        conn.execute(
            "INSERT INTO subscriptions (site, service, creator_id, name, auto_download, created_at) VALUES ('pawchive', 'patreon', '84167799', 'EVILBAKA', 1, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO library_posts (site, service, creator_id, post_id, file_count, updated_at) VALUES ('cumst', 'onlyfans', '39058172', '1', 1, ?1)",
            params![0],
        )
        .unwrap();
        drop(conn);
        // Pawchive EVILBAKA -> Kemono, cum.st; cum.st Belle -> Coomer.
        let mut rounds = 0;
        while core.link_my_creators(2).await > 0 {
            rounds += 1;
            assert!(rounds < 5);
        }
        let conn = db.conn().unwrap();
        let mut st = conn
            .prepare(
                "SELECT site, creator_id, other_site, other_id FROM creator_links ORDER BY 1, 3",
            )
            .unwrap();
        let rows: Vec<(String, String, String, Option<String>)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        println!("{rows:#?}");
        let has = |a: &str, b: &str, id: &str| {
            rows.iter()
                .any(|r| r.0 == a && r.2 == b && r.3.as_deref() == Some(id))
        };
        assert!(has("pawchive", "kemono", "84167799"));
        assert!(has("pawchive", "cumst", "9728757"));
        assert!(has("cumst", "coomer", "belledelphine"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Every site lists a creator's tags and filters their posts by one.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn tags_on_every_site() {
        use crate::sites::PostQuery;
        let tmp = std::env::temp_dir().join(format!("stashddl-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        use SiteId::*;
        for (site, service, id) in [
            (Pawchive, "patreon", "84167799"),
            (Kemono, "patreon", "84167799"),
            (Cumst, "patreon", "9728757"),
            (Coomer, "onlyfans", "belledelphine"),
        ] {
            let tags = core.creator_tags(site, service, id).await.unwrap();
            println!(
                "{site:?}: {:?}",
                tags.iter()
                    .take(5)
                    .map(|t| (&t.tag, t.count))
                    .collect::<Vec<_>>()
            );
            if site == Coomer {
                continue; // Belle's are scraping leftovers, all filtered out
            }
            let pick = tags.iter().min_by_key(|t| t.count).unwrap();
            let q = PostQuery {
                tag: Some(pick.tag.clone()),
                ..Default::default()
            };
            let page = core
                .creator_posts(site, service, id, &q, None)
                .await
                .unwrap();
            println!(
                "  tag {} -> {} posts, tags {:?}",
                pick.tag,
                page.items.len(),
                page.items.first().map(|p| &p.tags)
            );
            assert!(!page.items.is_empty() && page.items.len() as i64 <= pick.count.max(1) + 1);
            assert!(page.items.iter().all(|p| {
                p.tags.iter().any(|t| {
                    t.eq_ignore_ascii_case(&pick.label) || t.eq_ignore_ascii_case(&pick.tag)
                })
            }));
        }
        for site in [Kemono, Cumst] {
            let t = core.site_tags(site).await.unwrap();
            println!(
                "{site:?} site tags: {:?}",
                t.iter().take(5).map(|t| &t.label).collect::<Vec<_>>()
            );
            assert!(!t.is_empty());
            let q = PostQuery {
                tag: Some("overwatch".into()),
                ..Default::default()
            };
            let page = core.posts(site, &q).await.unwrap();
            assert!(
                page.items
                    .iter()
                    .all(|p| p.tags.iter().any(|t| t.eq_ignore_ascii_case("overwatch"))),
                "{site:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod mega_login {
    use crate::db::Db;
    use crate::http::Http;

    #[tokio::test]
    #[ignore]
    async fn reports_a_wrong_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let e = crate::external::mega_login(
            &http,
            "nobody.stashddl.test@example.com",
            "not-the-password",
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("wrong email or password"), "{e}");
        // A made-up session is refused, not mistaken for a working one.
        assert!(crate::external::mega_quota(&http, "bogus").await.is_err());

        let e = crate::external::pixeldrain_login(&http, "00000000-0000-0000-0000-000000000000")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("API key is wrong"), "{e}");
    }
}

mod mega_folder {
    use crate::db::Db;
    use crate::http::Http;

    #[tokio::test]
    #[ignore]
    async fn lists_a_folder_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let files = crate::external::list(
            &http,
            "https://mega.nz/folder/i7IEFRwL#iTyzjIuiSa-ae-Wkp_n7CQ",
            &[],
        )
        .await
        .unwrap();
        for f in &files {
            println!("{} {:?}", f.name, f.size);
        }
        // "Full Alt (4K)" carries two keys, and the first one isn't this folder's.
        assert_eq!(files.len(), 8);
        assert!(files
            .iter()
            .any(|f| f.name == "Shion 047 Full Alt (4K) EVILBAKA.mp4"));
    }
}

#[cfg(test)]
mod redgifs {
    use crate::db::Db;
    use crate::http::Http;

    #[tokio::test]
    #[ignore]
    async fn lists_and_resolves_a_watch_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let link = "https://www.redgifs.com/watch/wideoverduemammoth";
        let files = crate::external::list(&http, link, &[]).await.unwrap();
        println!("{files:?}");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "WideOverdueMammoth.mp4");
        assert!(files[0].size.unwrap_or(0) > 1_000_000);
        let src = crate::external::source(&http, link).await.unwrap();
        let resp = src
            .request(&http, 0)
            .header("Range", "bytes=0-7")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 206);
        let b = resp.bytes().await.unwrap();
        assert_eq!(&b[4..8], b"ftyp");
        let pic = crate::external::redgifs_picture(&http, link)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&pic[..3], &[0xFF, 0xD8, 0xFF]);
    }
}

#[cfg(test)]
mod cumst_neighbours {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::SiteId;

    /// `prev_id` is the newer post and `next_id` the older one, on cum.st
    /// as on Kemono (cum.st's own API names them the other way round).
    #[tokio::test]
    #[ignore]
    async fn next_is_the_older_post() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let p = crate::sites::onlyhaven::post(
            &http,
            SiteId::Cumst,
            "fansly",
            "510884658381070336",
            "983544431909031937",
        )
        .await
        .unwrap();
        let older = crate::sites::onlyhaven::post(
            &http,
            SiteId::Cumst,
            "fansly",
            "510884658381070336",
            p.next_id.as_deref().unwrap(),
        )
        .await
        .unwrap();
        assert!(
            older.published < p.published,
            "{} !< {}",
            older.published,
            p.published
        );
        let newer = crate::sites::onlyhaven::post(
            &http,
            SiteId::Cumst,
            "fansly",
            "510884658381070336",
            p.prev_id.as_deref().unwrap(),
        )
        .await
        .unwrap();
        assert!(
            newer.published > p.published,
            "{} !> {}",
            newer.published,
            p.published
        );
    }
}

mod creator_sync {
    use std::sync::Arc;
    use std::time::Instant;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{PostQuery, SiteId};

    /// The first read pages through the whole list; the next one, with the
    /// creator unchanged, uses the stored list and makes no page requests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn second_read_uses_the_stored_list() {
        let tmp = std::env::temp_dir().join(format!("stashddl-cs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        let (site, svc, cid) = (SiteId::Pawchive, "patreon", "84167799");
        let t = Instant::now();
        let first = core
            .all_creator_posts(site, svc, cid, None, |_| {})
            .await
            .unwrap();
        let t1 = t.elapsed();
        let t = Instant::now();
        let second = core
            .all_creator_posts(site, svc, cid, None, |_| {})
            .await
            .unwrap();
        let t2 = t.elapsed();
        println!(
            "first {} posts in {t1:?}, second {} in {t2:?}",
            first.len(),
            second.len()
        );
        assert!(first.len() > 50);
        assert_eq!(first.len(), second.len());
        // The creator page pages through the stored list too.
        let page = core
            .creator_posts(site, svc, cid, &PostQuery::default(), None)
            .await
            .unwrap();
        assert_eq!(page.total, Some(first.len() as i64));
        assert_eq!(page.items.len(), 100.min(first.len()));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

mod pawchive_archive_passwords {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::SiteId;

    /// Passwords users entered on Pawchive are on the post page, per archive.
    #[tokio::test]
    #[ignore]
    async fn read_from_the_post_page() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let m = crate::sites::kemono::page_archive_passwords(
            &http,
            SiteId::Pawchive,
            "patreon",
            "11221479",
            "154892187",
        )
        .await
        .unwrap();
        println!("{m:?}");
        assert_eq!(m.len(), 2);
    }
}

#[cfg(test)]
mod kemono_inline {
    use crate::db::Db;
    use crate::http::Http;
    use crate::sites::SiteId;

    /// Kemono keeps images placed in the post text only in its HTML; they
    /// are files of the post too (Pawchive lists the same post's 9 files).
    #[tokio::test]
    #[ignore]
    async fn inline_images_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let p =
            crate::sites::kemono::post(&http, SiteId::Kemono, "patreon", "77270334", "147744452")
                .await
                .unwrap();
        for f in &p.files {
            println!("{} {}", f.name, f.url);
        }
        assert_eq!(p.files.len(), 9);
    }
}

mod boorus {
    use crate::boorus::{lookup_md5, Booru, BooruAccount};

    /// Known posts on the boorus that answer without an account.
    #[tokio::test]
    #[ignore]
    async fn booru_md5_lookups() {
        let http = super::api_http();
        for (b, md5) in [
            (Booru::parse("danbooru").unwrap(), "c259c173a95ae3d28b280907810150be"),
            (Booru::parse("safebooruorg").unwrap(), "7e1c6fb33146e04492cb41f398bd48e6"),
            (Booru::parse("e621").unwrap(), "0be4a25b46cfce2680fad71e8284b78e"),
            (Booru::parse("yandere").unwrap(), "6401b51be69bdd7e646e9d2ccb9f716d"),
            (Booru::parse("konachan").unwrap(), "d925bafc29c507158a7634b6c3382c02"),
            (Booru::parse("tbib").unwrap(), "7035bbbd6b0d881caee4cffc89166e97"),
            (Booru::parse("xbooru").unwrap(), "fdd1a9082be2c537f5a9de08a09ff788"),
            (Booru::parse("sakugabooru").unwrap(), "7c8b517e97b9d06d0ede561a61f3f6f0"),
            (Booru::parse("rule34hentai").unwrap(), "e219c6bea607c188ba09d3a9b6d4a123"),
        ] {
            let p = lookup_md5(&http, b, &BooruAccount::default(), md5).await.unwrap().expect("post");
            println!("{b:?} {} {} {:?}", p.id, p.url, p.tags);
            assert_eq!(p.md5.as_deref(), Some(md5));
            assert!(!p.tags.is_empty());
            let none = lookup_md5(&http, b, &BooruAccount::default(), "00000000000000000000000000000000").await.unwrap();
            assert!(none.is_none(), "{b:?}");
        }
    }

    /// A creator's artist tag, post count and first two pages on the boorus
    /// that answer without an account.
    #[tokio::test]
    #[ignore]
    async fn booru_creator_search() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        // (Danbooru hides a banned artist's files without an account.)
        for (key, artist) in [("danbooru", "ixy"), ("safebooruorg", "sakimichan"), ("e621", "sakimichan"), ("yandere", "sakimichan"), ("konachan", "sakimichan")] {
            let b = Booru::parse(key).unwrap();
            let tag = crate::boorus::artist_tag(&http, b, &acct, artist).await.unwrap();
            assert_eq!(tag.as_deref(), Some(artist), "{key}");
            let count = crate::boorus::post_count(&http, b, &acct, artist).await.unwrap();
            let (page, next) = crate::boorus::search_posts(&http, b, &acct, artist, None).await.unwrap();
            let first = page.first().expect("posts");
            println!("{key}: {count:?} posts; page 1: {} next {next:?}; {} {:?} {:?}", page.len(), first.url, first.preview_url, first.file_url);
            assert!(count.unwrap_or(0) > 60, "{key}");
            assert!(first.preview_url.is_some(), "{key}");
            let (page2, _) = crate::boorus::search_posts(&http, b, &acct, artist, next.as_deref()).await.unwrap();
            assert!(!page2.is_empty() && page2[0].id != first.id, "{key}");
            assert!(crate::boorus::artist_tag(&http, b, &acct, "zzqqxx_no_such_artist").await.unwrap().is_none(), "{key}");
        }
    }

    /// The boorus without a count: a search's first two pages, and a file.
    #[tokio::test]
    #[ignore]
    async fn booru_search_uncounted() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        for (key, search) in [("rule34hentai", "Ivy_Valentine"), ("tbib", "fox_ears"), ("xbooru", "blonde_hair"), ("sakugabooru", "effects")] {
            let b = Booru::parse(key).unwrap();
            let (page, next) = crate::boorus::search_posts(&http, b, &acct, search, None).await.unwrap();
            let first = page.first().expect(key).clone();
            println!("{key}: page 1: {} next {next:?}; {} {:?} {:?} {:?}", page.len(), first.url, first.preview_url, first.file_url, first.tags);
            assert!(first.preview_url.is_some() && first.file_url.is_some(), "{key}");
            let (page2, _) = crate::boorus::search_posts(&http, b, &acct, search, next.as_deref()).await.unwrap();
            assert!(!page2.is_empty() && page2[0].id != first.id, "{key}");
            let file = first.file_url.unwrap();
            if key == "xbooru" {
                continue; // img.xbooru.com: not reachable from the test environment
            }
            let res = crate::boorus::Booru::file_request(http.client().get(&file), &file)
                .header(reqwest::header::RANGE, "bytes=0-99")
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "{key}: {file} {}", res.status());
        }
        let b = Booru::parse("rule34hentai").unwrap();
        assert!(crate::boorus::artist_tag(&http, b, &acct, "Ivy_Valentine").await.unwrap().is_some());
        assert!(crate::boorus::artist_tag(&http, b, &acct, "zzqqxx_no_such_artist").await.unwrap().is_none());
    }

    /// Rule34Hentai and rule34.us counts (from the last list page).
    #[tokio::test]
    #[ignore]
    async fn booru_page_counts() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        for (k, q) in [("rule34hentai", "dross"), ("rule34us", "dross")] {
            let b = Booru::parse(k).unwrap();
            let n = crate::boorus::post_count(&http, b, &acct, q).await.unwrap();
            println!("{k} {q}: {n:?}");
            assert!(n.is_some_and(|n| n > 0));
        }
    }

    /// Tag lookups while typing (one request per booru).
    #[tokio::test]
    #[ignore]
    async fn booru_tag_lookup() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        for key in ["danbooru", "gelbooru", "e621", "yandere"] {
            let Some(b) = Booru::parse(key) else { continue };
            let v = crate::boorus::remote_tag_suggestions(&http, b, &acct, "overw").await;
            println!("{key}: {:?}", v.as_ref().map(|v| v.as_ref().map(|v| v.iter().take(4).map(|t| (t.name.clone(), t.count, t.kind.clone())).collect::<Vec<_>>())));
        }
    }

    /// Sankaku Channel and Idol Complex (one API, ids of letters and digits).
    #[tokio::test]
    #[ignore]
    async fn booru_sankaku() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        let chan = Booru::parse("sankaku").unwrap();
        let p = lookup_md5(&http, chan, &acct, "52b6ea098c38bdd2a9fa5e0ddfb02abb").await.unwrap().expect("post");
        println!("sankaku {} {:?}", p.id, p.tags.iter().take(6).collect::<Vec<_>>());
        assert_eq!(p.id, "9PMw6WK22RB");
        assert!(p.tags.iter().any(|t| t.starts_with("series:")) && p.created.is_some());
        let (page, next) = crate::boorus::search_posts(&http, chan, &acct, "dross", None).await.unwrap();
        println!("sankaku dross page 1: {} next {next:?}", page.len());
        assert!(!page.is_empty() && page[0].preview_url.is_some());
        let full = crate::boorus::full_post(&http, chan, &acct, &page[0].id).await.unwrap().expect("full");
        assert_eq!(full.id, page[0].id);
        let n = crate::boorus::post_count(&http, chan, &acct, "dross").await.unwrap();
        let artist = crate::boorus::artist_tag(&http, chan, &acct, "dross").await.unwrap();
        println!("sankaku dross: {n:?} posts, artist tag {artist:?}");
        assert!(n.is_some_and(|n| n > 0));
        let idol = Booru::parse("idolcomplex").unwrap();
        let (page, _) = crate::boorus::search_posts(&http, idol, &acct, "cosplay", None).await.unwrap();
        println!("idol cosplay page 1: {} {:?}", page.len(), page.first().map(|p| (&p.url, &p.tags)));
        assert!(page.len() >= 20 && page[0].md5.is_some());
    }

    /// rule34.us (pages: file read from the post page) and rule34.xyz (its
    /// JSON API, no hashes).
    #[tokio::test]
    #[ignore]
    async fn booru_rule34_us_xyz() {
        let http = super::api_http();
        let acct = BooruAccount::default();
        let us = Booru::parse("rule34us").unwrap();
        let md5 = "40647d2e5403ee4837c5eb271f950cb0";
        let p = lookup_md5(&http, us, &acct, md5).await.unwrap().expect("post");
        println!("rule34us {} {:?} {:?}", p.id, p.file_url, p.tags);
        assert_eq!(p.id, "13854353");
        assert!(p.file_url.as_deref().is_some_and(|f| f.ends_with(&format!("{md5}.png"))));
        assert!(p.tags.iter().any(|t| t.starts_with("series:")) && p.tags.iter().any(|t| t == "1girls"));
        assert!(lookup_md5(&http, us, &acct, "00000000000000000000000000000000").await.unwrap().is_none());
        let (page, next) = crate::boorus::search_posts(&http, us, &acct, "arknights", None).await.unwrap();
        println!("rule34us page 1: {} next {next:?}", page.len());
        assert!(page.len() >= 40 && page[0].md5.is_some() && page[0].preview_url.is_some());
        let (page2, _) = crate::boorus::search_posts(&http, us, &acct, "arknights", next.as_deref()).await.unwrap();
        assert!(!page2.is_empty() && page2[0].id.parse::<i64>().unwrap() < page.last().unwrap().id.parse::<i64>().unwrap());
        let full = crate::boorus::full_post(&http, us, &Default::default(), &page[0].id).await.unwrap().expect("full");
        let file = full.file_url.unwrap();
        let res = Booru::file_request(http.client().get(&file), &file).header(reqwest::header::RANGE, "bytes=0-99").send().await.unwrap();
        assert!(res.status().is_success(), "{file} {}", res.status());

        let xyz = Booru::parse("rule34xyz").unwrap();
        let (page, next) = crate::boorus::search_posts(&http, xyz, &acct, "pokemon", None).await.unwrap();
        let first = page.first().expect("posts").clone();
        println!("rule34xyz page 1: {} next {next:?}; {} {:?} {:?}", page.len(), first.url, first.preview_url, first.file_url);
        assert!(page.len() >= 60 && first.file_url.is_some() && first.preview_url.is_some());
        let (page2, _) = crate::boorus::search_posts(&http, xyz, &acct, "pokemon", next.as_deref()).await.unwrap();
        assert!(!page2.is_empty() && page2[0].id != first.id);
        let full = crate::boorus::full_post(&http, xyz, &Default::default(), &first.id).await.unwrap().expect("full");
        println!("rule34xyz tags {:?}", full.tags);
        assert!(full.tags.iter().any(|t| t == "series:pokemon"));
        for url in [first.file_url.unwrap(), first.preview_url.unwrap()] {
            let res = Booru::file_request(http.client().get(&url), &url).header(reqwest::header::RANGE, "bytes=0-99").send().await.unwrap();
            assert!(res.status().is_success(), "{url} {}", res.status());
        }
        assert_eq!(crate::boorus::artist_tag(&http, xyz, &acct, "christian2005am").await.unwrap().as_deref(), Some("christian2005am"));
    }
}

fn api_http() -> crate::http::Http {
    let path = std::env::temp_dir().join(format!("stashddl-btest-{}.db", std::process::id()));
    crate::http::Http::new(crate::db::Db::open(&path).unwrap()).unwrap()
}
