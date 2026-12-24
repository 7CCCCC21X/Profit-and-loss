//! 一天的汇总只给一小份(top)、只给变了的(since): 和整份对得上, 说不准的时候给整份。

use serde_json::{json, Value};

use super::page::{page, run_node};
use super::support::*;
use crate::rounds::{RoundResult, State};
use crate::web::engine::Engine;
use crate::web::{gunzip, row_fields, ROUND_FIELDS};

fn trader(number: i64) -> String {
    canonical(&format!("0x{:040x}", 0xabc000 + number))
}

/// 第 `number` 轮: 四个人各吃一笔单。买的人、份数、价格都跟着轮次变; 每隔几轮有两个人买得一模一样(盈亏、成交额都相同, 排名靠地址分先后)。
fn deal(bench: &Bench, number: i64) {
    let start = MIDNIGHT + number * 300;
    let market = make_market(market_id_of(start), start, Some(if number % 3 == 0 { "Up" } else { "Down" }));
    let events = (0..4)
        .map(|place| {
            let same = place == 1 && number % 4 == 0; // 和上一个人买得一样
            let (shares, price) = if same { (20 + number % 7, 40) } else { (20 + number % 7 + place * 5, 40 + place * 6) };
            let buyer = trader((number * 7 + place * 11) % 60);
            taker_buy_at(market.clone(), &buyer, if place == 3 { DOWN } else { UP }, &shares.to_string(), &format!("0.{price}"), &iso(start + 30 + place * 20))
        })
        .collect();
    settle_events(&bench.cache, start, events);
}

fn unpack(payload: &[u8]) -> Value {
    serde_json::from_slice(&gunzip(payload).unwrap()).unwrap()
}

fn whole(engine: &Engine) -> Value {
    unpack(&engine.day_payload(day()).unwrap().1)
}

fn changed(engine: &Engine, since: &Value) -> Option<Value> {
    engine.day_delta(day(), since.as_str().unwrap()).unwrap().map(|packed| unpack(&packed))
}

#[test]
fn the_small_copy_agrees_with_the_whole() {
    let bench = Bench::new("brief-top");
    (0..40).for_each(|number| deal(&bench, number));
    let engine = bench.engine();
    let full = whole(&engine);
    let rows = full["rows"].as_array().unwrap();
    assert!(rows.len() > 50, "{}", rows.len());

    let small = unpack(&engine.day_brief(day(), 7, None).unwrap().1);
    assert_eq!(small["rows"].as_array().unwrap()[..], rows[..7]);
    assert_eq!((&small["brief"]["top"], &small["brief"]["accounts"], &small["brief"]["asked"]), (&json!(7), &json!(rows.len()), &Value::Null));
    for (name, value) in full.as_object().unwrap() {
        assert!(name == "rows" || small[name] == *value, "{name} 和整份里的不一样");
    }
    assert_eq!(small.as_object().unwrap().len(), full.as_object().unwrap().len() + 1);

    // 要的比全部还多: 就是全部
    let all = unpack(&engine.day_brief(day(), 1000, None).unwrap().1);
    assert_eq!(all["rows"], full["rows"]);
    // 问一个地址: 大小写不论, 前几名里没有它也给它那一行; 这一天没有它的, 只回它是谁
    let last = &rows[rows.len() - 1];
    let asked = unpack(&engine.day_brief(day(), 7, Some(&last[0].as_str().unwrap().to_uppercase().replace("0X", "0x"))).unwrap().1)["brief"]["asked"].clone();
    assert_eq!((&asked["rank"], &asked["lossRank"], &asked["row"]), (&json!(rows.len()), &json!(1), last));
    assert_eq!(unpack(&engine.day_brief(day(), 7, Some(STRANGER)).unwrap().1)["brief"]["asked"], json!({"address": STRANGER.to_lowercase()}));

    // 又结算了一轮: 小份跟着换
    deal(&bench, 40);
    let newer = unpack(&engine.day_brief(day(), 7, None).unwrap().1);
    assert_eq!((&newer["settled"], &newer["signature"]), (&json!(41), &whole(&engine)["signature"]));
}

#[test]
fn the_page_reads_the_same_numbers_from_the_small_copy() {
    let bench = Bench::new("brief-page");
    (0..40).for_each(|number| deal(&bench, number));
    let engine = bench.engine();
    let full = whole(&engine);
    let addresses: Vec<String> = full["rows"].as_array().unwrap().iter().map(|row| row[0].as_str().unwrap().to_lowercase()).chain([STRANGER.to_lowercase()]).collect();
    let small = |address: &str| unpack(&engine.day_brief(day(), 7, Some(address).filter(|text| !text.is_empty())).unwrap().1);
    let asked: serde_json::Map<String, Value> = addresses.iter().map(|address| (address.clone(), small(address))).collect();
    let input = json!({"full": full, "small": small(""), "asked": asked, "fields": row_fields(), "roundFields": ROUND_FIELDS});
    let Some(seen) = run_node(
        &page(
            r#"
            const names = (list) => Object.fromEntries(list.map((name, index) => [name, index]));
            PB.R = names(input.fields); PB.D = names(input.roundFields);
            PB.meta = { utcOffset: 28800, interval: 300, fields: input.fields }; PB.statusAt = 1;
            const calls = [], date = input.full.date, copy = (value) => JSON.parse(JSON.stringify(value));
            PB.status = { days: [{ date, signature: input.full.signature, settled: input.full.settled, missing: 0 }] };
            PB.source = { day: (day, options) => {
              calls.push(options ? (options.top ? 'top ' + options.top + (options.address ? ' ' + options.address : '') : 'since') : 'whole');
              return Promise.resolve(copy(options && options.top ? (options.address ? input.asked[options.address] : input.small) : input.full));
            } };
            (async () => {
              const ctx = { end: date, days: 1, rolling: null }, bad = [];
              const board = await PB.data.spanBrief(ctx);
              const shape = { rows: board.rows.length, people: board.people(), settled: board.settled };
              const summary = board.summary();
              // 前几名里的地址不用再问; 别的问一次, 再打开不再问
              await PB.data.spanBrief(ctx, input.full.rows[2][0]);
              const last = input.full.rows[input.full.rows.length - 1][0];
              await PB.data.spanBrief(ctx, last);
              await PB.data.spanBrief(ctx, last);
              const asked = calls.splice(0);
              const seen = {};
              for (const address of Object.keys(input.asked)) {
                const range = await PB.data.spanBrief(ctx, address);
                seen[address] = [range.row(address), range.standing(address)];
              }
              calls.splice(0);
              const whole = await PB.data.wholeOf(board);
              await PB.data.wholeOf(board);
              for (const address of Object.keys(input.asked)) {
                if (JSON.stringify(seen[address]) !== JSON.stringify([whole.row(address), whole.standing(address)])) bad.push(address);
                if (JSON.stringify(board.standing(address)) !== JSON.stringify(whole.standing(address))) bad.push('board ' + address);
              }
              const again = await PB.data.spanBrief(ctx);
              output({ shape, asked, bad, calls, same: JSON.stringify(summary) === JSON.stringify(whole.summary()), topGain: summary.topGain,
                known: !!whole.row(last), whole: again === whole && !again.brief, last: last.toLowerCase() });
            })();
            "#,
        ),
        &input,
    ) else {
        return;
    };
    let last = seen["last"].as_str().unwrap();
    assert_eq!(seen["shape"], json!({"rows": 7, "people": addresses.len() - 1, "settled": 40}));
    assert_eq!(seen["asked"], json!(["top 300", format!("top 300 {last}")]));
    assert_eq!(seen["bad"], json!([]), "名次或那一行和整份里的不一样");
    assert_eq!((&seen["calls"], &seen["known"], &seen["whole"]), (&json!(["whole"]), &json!(true), &json!(true)));
    // 前 10 名合计要看前 10 行, 这里一共只给了 7 行; 别的合计和从整份加出来的一样
    assert_eq!(seen["same"], json!(false));
}

#[test]
fn what_changed_since_adds_up_to_the_whole() {
    let bench = Bench::new("brief-since");
    let engine = bench.engine();
    (0..30).filter(|number| *number != 17).for_each(|number| deal(&bench, number));
    let first = whole(&engine);
    // 一轮都没多: 什么都没变
    let same = changed(&engine, &first["signature"]).unwrap();
    assert_eq!((&same["rows"], &same["rounds"], &same["since"]), (&json!([]), &json!([]), &first["signature"]));

    let mut steps = vec![json!({"old": first, "delta": same, "full": whole(&engine)})];
    // 多一轮; 多几轮、其中一轮没开出来; 补上一轮早先缺的
    for group in [vec![30], vec![31, 33, 34], vec![17], vec![35]] {
        let old = whole(&engine);
        if group.len() > 1 {
            bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 32 * 300, State::Missing), (MIDNIGHT + 34 * 300) as f64).unwrap();
        }
        for number in group {
            deal(&bench, number);
        }
        let delta = changed(&engine, &old["signature"]);
        steps.push(json!({"old": old, "delta": delta, "full": whole(&engine)}));
    }
    let sizes: Vec<Value> = steps.iter().map(|step| json!([step["delta"]["rounds"].as_array().map(Vec::len), step["full"]["settled"]])).collect();
    assert_eq!(json!(sizes), json!([[0, 29], [1, 30], [3, 33], [1, 34], [1, 35]]));
    let rows = |step: &Value, part: &str| step[part]["rows"].as_array().unwrap().len();
    assert!(rows(&steps[1], "delta") <= 5 && rows(&steps[1], "full") > 40, "只给变了的地址");

    let input = json!({"steps": steps, "fields": row_fields()});
    let script = page(
        r#"
        PB.R = Object.fromEntries(input.fields.map((name, index) => [name, index]));
        output(input.steps.map((step) => {
          if (!step.delta) return 'none';
          const before = JSON.stringify(step.old), merged = PB.calc.mergeDay(step.old, step.delta);
          return [JSON.stringify(merged) === JSON.stringify(step.full), JSON.stringify(step.old) === before];
        }));
        "#,
    );
    if let Some(seen) = run_node(&script, &input) {
        for (position, result) in seen.as_array().unwrap().iter().enumerate() {
            let known = steps[position]["delta"].is_object();
            assert_eq!(*result, if known { json!([true, true]) } else { json!("none") }, "第 {position} 步合出来的和整份不一样");
        }
    }
}

#[test]
fn the_whole_is_sent_when_the_change_is_unclear() {
    let bench = Bench::new("brief-unclear");
    let engine = bench.engine();
    (0..30).for_each(|number| deal(&bench, number));
    let old = whole(&engine)["signature"].clone();
    for odd in ["", "x", "5", "5.9.30.0.1.30", &old.as_str().unwrap().replacen('5', "4", 1)] {
        assert_eq!(engine.day_delta(day(), odd).unwrap(), None, "{odd}");
    }
    // 有一轮重拉过: 从那一份加不出现在的
    deal(&bench, 3);
    assert_eq!(changed(&engine, &old), None);
    let newer = whole(&engine)["signature"].clone();
    // 有一轮删掉了
    bench.cache.delete_rounds(SERIES, &[MIDNIGHT + 600]).unwrap();
    assert_eq!(changed(&engine, &newer), None);
    // 隔了太多轮
    let before = whole(&engine)["signature"].clone();
    (30..70).for_each(|number| deal(&bench, number));
    assert_eq!(changed(&engine, &before), None);
}

#[test]
fn the_page_asks_only_for_what_changed() {
    let bench = Bench::new("brief-ask");
    let engine = bench.engine();
    (0..30).for_each(|number| deal(&bench, number));
    let first = whole(&engine);
    deal(&bench, 30);
    let delta = changed(&engine, &first["signature"]).unwrap();
    let second = whole(&engine);
    deal(&bench, 31);
    let third = whole(&engine);
    let input = json!({"first": first, "delta": delta, "second": second, "third": third, "fields": row_fields(), "roundFields": ROUND_FIELDS});
    let script = page(
        r#"
        const names = (list) => Object.fromEntries(list.map((name, index) => [name, index]));
        PB.R = names(input.fields); PB.D = names(input.roundFields); PB.meta = { utcOffset: 28800, interval: 300, fields: input.fields };
        const date = input.first.date, calls = [], copy = (value) => JSON.parse(JSON.stringify(value));
        let replies = [input.first, input.delta, input.delta, input.third];
        PB.source = { day: (day, options) => { calls.push(options && options.since ? options.since : 'whole'); return Promise.resolve(copy(replies.shift())); } };
        const settle = (full) => { PB.status = { days: [{ date, signature: full.signature, settled: full.settled }] }; PB.statusAt = Date.now() + 10; };
        const rest = () => new Promise((done) => setTimeout(done, 20));
        const plain = (day) => JSON.stringify(Object.assign({}, day, { index: undefined, roundIndex: undefined, end: undefined }));
        (async () => {
          const seen = [];
          settle(input.first);
          await rest();
          const old = await PB.data.day(date);
          seen.push(plain(old) === JSON.stringify(input.first));
          settle(input.second);
          await rest();
          const merged = await PB.data.day(date);
          seen.push(plain(merged) === JSON.stringify(input.second), merged.index.size === merged.rows.length, plain(old) === JSON.stringify(input.first));
          // 答的不是问的那一份(since 对不上): 不硬合, 整份重新要
          settle(input.third);
          await rest();
          seen.push(plain(await PB.data.day(date)) === JSON.stringify(input.third));
          output({ seen, calls });
        })();
        "#,
    );
    let Some(seen) = run_node(&script, &input) else {
        return;
    };
    assert_eq!(seen["seen"], json!([true, true, true, true, true]));
    assert_eq!(seen["calls"], json!(["whole", input["first"]["signature"], input["second"]["signature"], "whole"]));
}

#[test]
fn the_board_answers_with_a_part_when_asked() {
    let board = super::site::Kit::new("brief-http").open();
    let full = board.get_json("/api/day?date=2026-12-03");
    let small = board.get_json(&format!("/api/day?date=2026-12-03&top=1&address={ME}"));
    assert_eq!((small["rows"].as_array().unwrap().len(), &small["brief"]["accounts"]), (1, &json!(full["rows"].as_array().unwrap().len())));
    assert_eq!(small["brief"]["asked"]["address"], ME.to_lowercase());
    let recent = board.get_json("/api/recent?hours=24&top=1");
    assert_eq!((&recent["rolling"], recent["rows"].as_array().unwrap().len(), &recent["brief"]["top"]), (&json!(true), 1, &json!(1)));
    for wrong in ["top=0", "top=1001", "top=x", "top=5&address=0x12"] {
        board.ask("GET", &format!("/api/day?date=2026-12-03&{wrong}")).expect(400);
        board.ask("GET", &format!("/api/recent?hours=24&{wrong}")).expect(400);
    }
    // 手上那一份就是现在的: 什么都没变; 认不得的照旧给整份
    let same = board.get_json(&format!("/api/day?date=2026-12-03&since={}", full["signature"].as_str().unwrap()));
    assert_eq!((&same["since"], &same["rows"], &same["signature"]), (&full["signature"], &json!([]), &full["signature"]));
    assert_eq!(board.get_json("/api/day?date=2026-12-03&since=whatever"), full);
}
