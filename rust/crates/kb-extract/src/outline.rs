//! PDF outline extraction: the document's section hierarchy for the tree arm.
//!
//! This is a port of EVAL-2's prototype (`rust/crates/kb-eval/scripts/outline.py`),
//! with the same two methods and the same rules:
//!
//! * **bookmarks** — the PDF's own outline. pdfium exposes it as a tree; each
//!   bookmark's destination gives its page. The bookmark's nesting is the level,
//!   but a title that carries its own numbering ("2.1.1") is trusted over the
//!   nesting, because producers sometimes elide parent bookmarks and the number
//!   in the title is exact.
//! * **headings** — no bookmarks. Every page's text is scanned for a numbered
//!   heading ("3.4 Title", "Chapter 3 …"). Table-of-contents pages are skipped
//!   first, or every heading would be "discovered" on the contents page and win
//!   the first-occurrence dedupe.
//! * **none** — neither produced anything. Reported, not silently dropped, so a
//!   corpus with missing structure is visible.
//!
//! End pages follow the rule a reader uses: a section ends on the page before
//! the next section at the same or a higher level starts. A section that shares
//! its start page with its first child therefore has a one-page span, which is
//! the honest answer.
//!
//! Page numbers in [`OutlineNode`] are **zero-based**, matching
//! `PageText.page`; the prototype printed 1-based PDF pages and the conversion
//! happens here, once.

use std::collections::HashSet;

use kb_core::tree::{Outline, OutlineMethod, OutlineNode, numbering_level};
use pdfium_render::prelude::{PdfDocument, Pdfium};

/// Parse the PDF's bookmark tree, in document order.
///
/// A bookmark with no destination is skipped but its children are still
/// visited: it groups rather than points at a page.
#[must_use]
pub fn bookmark_nodes(document: &PdfDocument<'_>) -> Vec<OutlineNode> {
    let Some(root) = document.bookmarks().root() else {
        return Vec::new();
    };
    let mut raw: Vec<(String, u32, u32)> = Vec::new();
    {
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<(pdfium_render::prelude::PdfBookmark<'_>, u32)> = vec![(root, 1)];
        while let Some((bookmark, depth)) = stack.pop() {
            // A cyclic outline must not loop forever: producers do write them.
            let handle = handle_of(&bookmark);
            if !visited.insert(handle) {
                continue;
            }
            if let Some(title) = bookmark.title()
                && let Some(page) = bookmark
                    .destination()
                    .and_then(|destination| destination.page_index().ok())
            {
                raw.push((clean_title(&title), depth, u32::try_from(page).unwrap_or(0)));
            }
            // DFS pre-order: the next sibling waits while the children are
            // visited, because document order is what end pages depend on.
            if let Some(sibling) = bookmark.next_sibling() {
                stack.push((sibling, depth));
            }
            let mut children: Vec<pdfium_render::prelude::PdfBookmark<'_>> =
                bookmark.iter_direct_children().collect();
            children.reverse();
            for child in children {
                stack.push((child, depth + 1));
            }
        }
    }
    raw.into_iter()
        .map(|(title, depth, page)| {
            let level = numbering_level(&title).unwrap_or(depth.max(1));
            OutlineNode {
                title,
                level,
                start_page: page,
                end_page: page,
            }
        })
        .collect()
}

/// The internal handle of a bookmark, for the visited set.
///
/// `PdfBookmark` implements `Hash`, so hashing it is the supported identity
/// check; the hash is used here because the iterator needs an owned key and the
/// handle itself is private.
fn handle_of(bookmark: &pdfium_render::prelude::PdfBookmark<'_>) -> usize {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    bookmark.hash(&mut hasher);
    hasher.finish() as usize
}

/// Collapse whitespace and remove a stray trailing footnote marker.
#[must_use]
pub fn clean_title(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    strip_footnote_marker(&collapsed)
}

/// Remove a trailing " (3F )" / " (12)" that bookmark producers add.
fn strip_footnote_marker(text: &str) -> String {
    let trimmed = text.trim_end();
    let Some(open) = trimmed.rfind('(') else {
        return trimmed.to_string();
    };
    if !trimmed.ends_with(')') {
        return trimmed.to_string();
    }
    let inner = &trimmed[open + 1..trimmed.len() - 1];
    let mut digits = inner.chars();
    let first = digits.next();
    if first.is_some_and(|c| c.is_ascii_digit())
        && digits.all(|c| c.is_ascii_digit() || c.is_ascii_alphabetic() || c == ' ')
        && inner.len() <= 6
    {
        return trimmed[..open].trim_end().to_string();
    }
    trimmed.to_string()
}

/// Numbered headings found in page text, in document order, first wins.
///
/// `pages` is one string per page, zero-based, with empty strings for pages
/// that have no text layer.
#[must_use]
pub fn heading_nodes(pages: &[String]) -> Vec<OutlineNode> {
    // Page furniture: a line printed on three or more pages once its digits
    // are gone ("2 Kelas VIII SMP/MTs Semester 1", "Ilmu Pengetahuan Alam 3")
    // is a running header or footer, not a heading. Chapter-word lines are
    // exempt: a "Bab 1 Vektor" running header is still that chapter, and the
    // first-wins dedupe below keeps only its first page.
    let furniture = furniture_keys(pages);
    // A book with two or more chapter headings is structured by them; its
    // bare "3. Mistar" lines are list items and exercises, not chapters.
    // Counted by chapter number, not by line: a running header "Tema 6:
    // Panas dan Perpindahannya 13" changes its page number on every page, and
    // a one-tema book is not a chaptered one.
    let chaptered = pages
        .iter()
        .filter(|text| !is_toc_page(text))
        .flat_map(|text| text.lines())
        .map(plain_line)
        .filter_map(|line| chapter_number(line.trim()))
        .collect::<HashSet<_>>()
        .len()
        >= 2;
    let mut nodes: Vec<OutlineNode> = Vec::new();
    let mut seen: HashSet<(String, u32)> = HashSet::new();
    let mut chapter_lines: Vec<ChapterLine> = Vec::new();
    for (page_index, text) in pages.iter().enumerate() {
        if is_toc_page(text) {
            continue;
        }
        let plain: Vec<String> = text.lines().map(plain_line).collect();
        let lines: Vec<&str> = plain.iter().map(String::as_str).collect();
        for (index, line) in lines.iter().enumerate() {
            let candidate = line.trim();
            if candidate.is_empty() || candidate.chars().count() > 120 {
                continue;
            }
            // An instruction or a question ("Perhatikan gambar berikut ini!").
            if candidate.ends_with('!') || candidate.ends_with('?') {
                continue;
            }
            let is_chapter =
                chapter_parts(candidate).is_some() || subtema_parts(candidate).is_some();
            if !is_chapter && furniture.contains(&furniture_key(candidate)) {
                continue;
            }
            if !is_chapter && in_a_list(&lines, index) {
                continue;
            }
            if chaptered && !is_chapter && top_numbered_body(candidate).is_some() {
                continue;
            }
            let (title, level) = heading_of(candidate, &lines, index);
            let Some(mut title) = title else {
                continue;
            };
            if is_chapter {
                // "Subtema 1: Suhu dan Kalor 13" on every page is one subtema.
                title = strip_running_page_number(&title, &furniture);
            }
            let Some(level) = level else {
                continue;
            };
            // Drop a heading that is really a sentence or a figure caption.
            let words = title.split_whitespace().count();
            // "Bab 5 terdiri atas empat subbab, yaitu:" introduces a list.
            if words > 16 || title.ends_with('.') || title.ends_with(':') {
                continue;
            }
            // A heading opens with a capital or a number; "bab. Refleksi ini
            // berfungsi" is the tail of a wrapped sentence.
            if title.chars().next().is_some_and(char::is_lowercase) {
                continue;
            }
            if chaptered && let Some((word, number)) = chapter_number(candidate) {
                chapter_lines.push(ChapterLine {
                    word,
                    number,
                    title: title.clone(),
                    page: u32::try_from(page_index).unwrap_or(u32::MAX),
                });
                continue;
            }
            let key = (dedupe_key(&title), level);
            if !seen.insert(key) {
                continue;
            }
            nodes.push(OutlineNode {
                title,
                level,
                start_page: u32::try_from(page_index).unwrap_or(u32::MAX),
                end_page: u32::try_from(page_index).unwrap_or(u32::MAX),
            });
        }
    }
    // Numbered lines that start again from 1 time after time are lists and
    // exercises ("1. Al-Karim", "1. Wearpack"), not the book's chapters.
    let restarts = nodes
        .iter()
        .filter(|node| node.level == 1 && top_number(&node.title) == Some(1))
        .count();
    if restarts >= 3 {
        nodes.retain(|node| node.level != 1 || top_number(&node.title).is_none());
    }
    if chaptered {
        nodes.extend(consolidate_chapters(chapter_lines));
        // Stable: on a chapter's opening page the chapter comes before the
        // sections printed under it.
        nodes.sort_by_key(|node| (node.start_page, node.level));
    }
    nodes
}

/// The number of a top-level numbered heading ("3. Mistar" -> 3).
fn top_number(title: &str) -> Option<u32> {
    top_numbered_body(title)?;
    title
        .split_whitespace()
        .next()?
        .trim_end_matches('.')
        .parse()
        .ok()
}

/// "Source: www.example.com", "Sumber: Dok. Kemendikbud": the credit under
/// a picture.
fn is_picture_credit(line: &str) -> bool {
    let lower = line.to_lowercase();
    ["source:", "sumber:", "sumber gambar", "foto:"]
        .iter()
        .any(|word| lower.starts_with(word))
}

/// One chapter-word line seen by the heading scan.
struct ChapterLine {
    word: &'static str,
    number: u32,
    title: String,
    page: u32,
}

/// The chapters of a chaptered book from every chapter-word line in it.
///
/// Schoolbooks print the chapter as a running header on every page ("Bab 1 |
/// Mengubah Bentuk Energi 13"), list several chapters on a concept map or an
/// overview page, and use a second chapter word for exercises ("Part 1 Read the
/// following text"). So, per chapter:
///
/// - only the book's own chapter word counts: the one with the most numbers;
/// - a page naming two or more chapters is a listing, not where one starts;
/// - the chapter starts on the first other page that names it;
/// - its title is the form printed most often (a running header is complete
///   where an opening page may break the title over two lines);
/// - a chapter that comes out of order ("Bab 5" on page 11 before "Bab 1" on
///   page 20) is a reference, not a start, and is dropped.
fn consolidate_chapters(lines: Vec<ChapterLine>) -> Vec<OutlineNode> {
    use std::collections::HashMap;
    let mut numbers_of: HashMap<&'static str, HashSet<u32>> = HashMap::new();
    for line in &lines {
        numbers_of.entry(line.word).or_default().insert(line.number);
    }
    let Some(word) = numbers_of
        .iter()
        .max_by_key(|(word, numbers)| (numbers.len(), std::cmp::Reverse(**word)))
        .map(|(word, _)| *word)
    else {
        return Vec::new();
    };
    let lines: Vec<ChapterLine> = lines.into_iter().filter(|l| l.word == word).collect();
    // A title body printed under two or more chapter numbers ("Bab I
    // Fenomena", "Bab 9 - Buku Siswa", the book's own name in a footer) is a
    // recurring rubric, not a chapter's name.
    let mut numbers_of_body: HashMap<String, HashSet<u32>> = HashMap::new();
    for line in &lines {
        let body = chapter_body(&line.title);
        if !body.is_empty() {
            numbers_of_body.entry(body).or_default().insert(line.number);
        }
    }
    let rubric = |line: &ChapterLine| {
        numbers_of_body
            .get(&chapter_body(&line.title))
            .is_some_and(|numbers| numbers.len() >= 2)
    };
    // The rubric line still marks where its chapter is; it just does not
    // name it. Keep it, titled by the chapter word and number alone, so the
    // contents page or another printing can name the chapter.
    let lines: Vec<ChapterLine> = lines
        .into_iter()
        .map(|mut line| {
            if rubric(&line) {
                line.title = bare_chapter(&line.title);
            }
            line
        })
        .collect();
    let mut on_page: HashMap<u32, HashSet<u32>> = HashMap::new();
    for line in &lines {
        on_page.entry(line.page).or_default().insert(line.number);
    }
    let mut pages_of: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut titles: HashMap<u32, Vec<(String, u32)>> = HashMap::new();
    for line in &lines {
        titles
            .entry(line.number)
            .or_default()
            .push((line.title.clone(), line.page));
        if on_page.get(&line.page).is_some_and(|n| n.len() >= 2) {
            continue;
        }
        pages_of.entry(line.number).or_default().push(line.page);
    }
    let start: HashMap<u32, u32> = pages_of
        .into_iter()
        .map(|(number, pages)| (number, chapter_start(pages)))
        .collect();
    let mut chapters: Vec<(u32, u32, String)> = start
        .into_iter()
        .map(|(number, page)| (page, number, best_title(&titles[&number])))
        .collect();
    chapters.sort_unstable();
    keep_in_order(chapters)
        .into_iter()
        .map(|(page, _, title)| OutlineNode {
            title,
            level: 1,
            start_page: page,
            end_page: page,
        })
        .collect()
}

/// Where a chapter starts, from the pages that name it: the first page of the
/// longest run of them, pages at most [`CHAPTER_GAP`] apart. A running header
/// names the chapter on every page or every other page, so its run is the
/// chapter; a lone mention on an overview page before it is not the start.
fn chapter_start(mut pages: Vec<u32>) -> u32 {
    pages.sort_unstable();
    pages.dedup();
    let mut best = (0usize, pages.first().copied().unwrap_or(0));
    let mut run = (0usize, pages.first().copied().unwrap_or(0));
    let mut last: Option<u32> = None;
    for page in pages {
        if last.is_some_and(|last| page - last <= CHAPTER_GAP) {
            run.0 += 1;
        } else {
            run = (1, page);
        }
        if run.0 > best.0 {
            best = run;
        }
        last = Some(page);
    }
    best.1
}

/// Pages between two mentions of a chapter that still belong to one run.
const CHAPTER_GAP: u32 = 4;

/// The form of a chapter title printed most often; the earliest on a tie. A
/// form with nothing after the chapter number loses to one that names it.
fn best_title(forms: &[(String, u32)]) -> String {
    use std::collections::HashMap;
    let mut count: HashMap<String, (usize, u32, &str)> = HashMap::new();
    for (title, page) in forms {
        let entry = count
            .entry(dedupe_key(title))
            .or_insert((0, *page, title.as_str()));
        entry.0 += 1;
        entry.1 = entry.1.min(*page);
    }
    count
        .into_values()
        .max_by_key(|(n, page, title)| {
            let named = chapter_parts(title).is_some_and(|rest| !rest.trim().is_empty());
            (named, *n, std::cmp::Reverse(*page))
        })
        .map(|(_, _, title)| title.to_string())
        .unwrap_or_default()
}

/// The longest run of chapters whose numbers rise with the page, by
/// patience sorting: a chapter number out of that order is a cross-reference.
fn keep_in_order(chapters: Vec<(u32, u32, String)>) -> Vec<(u32, u32, String)> {
    let n = chapters.len();
    let mut best = vec![1usize; n];
    let mut previous = vec![usize::MAX; n];
    for i in 0..n {
        for j in 0..i {
            if chapters[j].1 < chapters[i].1 && best[j] + 1 > best[i] {
                best[i] = best[j] + 1;
                previous[i] = j;
            }
        }
    }
    let Some(mut at) = (0..n).max_by_key(|&i| (best[i], std::cmp::Reverse(i))) else {
        return Vec::new();
    };
    let mut keep = vec![false; n];
    loop {
        keep[at] = true;
        if previous[at] == usize::MAX {
            break;
        }
        at = previous[at];
    }
    chapters
        .into_iter()
        .zip(keep)
        .filter_map(|(chapter, kept)| kept.then_some(chapter))
        .collect()
}

/// The chapter word and its number ("Bab 3", "BAB IV", "Unit 2"), when the
/// line opens with one.
fn chapter_number(candidate: &str) -> Option<(&'static str, u32)> {
    chapter_parts(candidate)?;
    let lower = candidate.to_lowercase();
    let word = CHAPTER_WORDS
        .iter()
        .copied()
        .find(|word| lower.starts_with(word) && boundary_at(&lower, word.len()))?;
    let rest = lower[word.len()..].trim_start();
    let token: String = rest
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    if let Ok(number) = token.parse::<u32>() {
        return Some((word, number));
    }
    roman_value(&token).map(|number| (word, number))
}

/// A chapter title without its chapter word and number, for comparing
/// titles across chapters, digits dropped as in a running footer:
/// "Bab 2 - Buku Siswa 37" -> "buku siswa".
fn chapter_body(title: &str) -> String {
    furniture_key(&chapter_parts(title).unwrap_or_default())
}

/// A chapter title cut to its chapter word and number: "Bab 3 Tujuan
/// Pembelajaran" -> "Bab 3".
fn bare_chapter(title: &str) -> String {
    title
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The value of a roman numeral up to 3999, or `None`.
fn roman_value(token: &str) -> Option<u32> {
    if token.is_empty() || token.len() > 6 {
        return None;
    }
    let digit = |c: char| match c {
        'i' => Some(1),
        'v' => Some(5),
        'x' => Some(10),
        'l' => Some(50),
        'c' => Some(100),
        'd' => Some(500),
        'm' => Some(1000),
        _ => None,
    };
    let values: Option<Vec<u32>> = token.chars().map(digit).collect();
    let values = values?;
    let mut total = 0;
    for (i, value) in values.iter().enumerate() {
        if values.get(i + 1).is_some_and(|next| next > value) {
            total -= *value as i64;
        } else {
            total += *value as i64;
        }
    }
    u32::try_from(total).ok().filter(|v| *v > 0)
}

/// A running header carries the page number at its end ("Bab 1 | Mengubah
/// Bentuk Energi 13"): drop it, when the line recurs as page furniture.
fn strip_running_page_number(title: &str, furniture: &HashSet<String>) -> String {
    if !furniture.contains(&furniture_key(title)) {
        return title.to_string();
    }
    let trimmed = title.trim_end();
    let without = trimmed.trim_end_matches(|c: char| c.is_ascii_digit());
    if without.len() == trimmed.len() || !without.ends_with(' ') {
        return title.to_string();
    }
    let stripped = without
        .trim_end()
        .trim_end_matches(['|', '-', '–'])
        .trim_end()
        .to_string();
    // "Pelajaran 1" printed on many pages is the chapter's own number, not a
    // page number: keep a strip only when the chapter number survives it.
    if chapter_number(title).is_some() && chapter_number(&stripped) != chapter_number(title) {
        return title.to_string();
    }
    if subtema_parts(title).is_some() && subtema_parts(&stripped).is_none() {
        return title.to_string();
    }
    stripped
}

/// A line without the markup an OCR model writes around headings: leading
/// markdown heading marks (`## BAB 2`) and bold or italic wrappers
/// (`**Bab 1 Vektor**`).
fn plain_line(line: &str) -> String {
    let trimmed = line.trim().trim_start_matches('#').trim();
    let unwrapped = trimmed
        .trim_start_matches("**")
        .trim_end_matches("**")
        .trim_start_matches("__")
        .trim_end_matches("__");
    unwrapped.trim().to_string()
}

/// One line of a table of contents.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContentsEntry {
    title: String,
    level: u32,
    /// The page number printed after the title, when it is an arabic one.
    printed: Option<u32>,
}

/// Split a contents line into its title and its printed page number.
///
/// `Some(None)` is a line that ends in a roman page number (front matter:
/// "Kata Pengantar ... iii"); `None` is a line with no page number at all.
fn split_page_number(line: &str) -> (String, Option<Option<u32>>) {
    let trimmed = line.trim_end();
    let leader = |head: &str| head.ends_with(['.', '…', ' ', '\t']);
    let body_of = |head: &str| head.trim_end_matches(['.', '…', ' ', '\t']).to_string();
    // "Konsep Vektor...3", "Bab 3 DINAMIKA ...63", "Gaya ........ 10".
    let digits = trimmed
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .count();
    if (1..=4).contains(&digits) {
        let (head, number) = trimmed.split_at(trimmed.len() - digits);
        let body = body_of(head);
        if leader(head) && !body.is_empty() {
            return (body, Some(number.parse().ok()));
        }
    }
    // "Kata Pengantar...iii": front matter.
    let roman = trimmed
        .chars()
        .rev()
        .take_while(|c| matches!(c, 'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'))
        .count();
    if (1..=6).contains(&roman) {
        let head = &trimmed[..trimmed.len() - roman];
        let body = body_of(head);
        if leader(head) && !body.is_empty() {
            return (body, Some(None));
        }
    }
    (trimmed.to_string(), None)
}

/// The structural role of one line read from a table of contents, before
/// deciding whether the document uses chapter words (`Bab 1`, `Chapter 1`) or
/// numbered top-level sections (`1. Introduction`, `2. Methods`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentsKind {
    Chapter,
    Subtema,
    Lettered,
    TopNumbered,
    Dotted(u32),
}

struct RawContentsEntry {
    title: String,
    kind: ContentsKind,
    printed: Option<u32>,
}

/// The entries of a document's table of contents, in order.
///
/// Works for both chaptered books (`Bab 1 Vektor` / `Chapter 1` at level 1,
/// `A. Konsep` / `Subtema 1` at level 2, `1. Sub` / `1.1 Sub` at level 3) and
/// numbered reports, manuals or papers (`1. Introduction` at level 1,
/// `1.1 Scope` at level 2, `1.1.1 Detail` at level 3). Front matter with roman
/// page numbers and unnumbered extras are left out. A chapter line without a
/// page number takes the page of the entry after it, where its first section
/// starts.
fn contents_entries(pages: &[String]) -> Vec<ContentsEntry> {
    let mut raw_entries: Vec<RawContentsEntry> = Vec::new();
    for text in pages.iter().filter(|text| is_toc_page(text)) {
        for raw in text.lines() {
            let line = plain_line(raw);
            if line.is_empty() {
                continue;
            }
            let (body, number) = split_page_number(&line);
            if matches!(number, Some(None)) {
                continue;
            }
            let printed = number.flatten();
            let kind = if chapter_parts(&body).is_some() {
                ContentsKind::Chapter
            } else if printed.is_none() {
                continue;
            } else if subtema_parts(&body).is_some() {
                ContentsKind::Subtema
            } else if lettered_body(&body).is_some() {
                ContentsKind::Lettered
            } else if let Some(num) = dotted_number(&body) {
                let depth = u32::try_from(num.split('.').count()).unwrap_or(2).max(2);
                ContentsKind::Dotted(depth)
            } else if top_numbered_body(&body).is_some() {
                ContentsKind::TopNumbered
            } else {
                continue;
            };
            raw_entries.push(RawContentsEntry {
                title: clean_title(&body),
                kind,
                printed,
            });
        }
    }
    for index in (0..raw_entries.len()).rev() {
        if raw_entries[index].printed.is_none() {
            raw_entries[index].printed = raw_entries.get(index + 1).and_then(|next| next.printed);
        }
    }
    raw_entries.retain(|entry| entry.printed.is_some());

    let chaptered = raw_entries
        .iter()
        .filter(|e| matches!(e.kind, ContentsKind::Chapter))
        .count()
        >= 2;
    let has_top_numbered = raw_entries
        .iter()
        .any(|e| matches!(e.kind, ContentsKind::TopNumbered));

    raw_entries
        .into_iter()
        .map(|entry| {
            let level = if chaptered {
                match entry.kind {
                    ContentsKind::Chapter => 1,
                    ContentsKind::Subtema | ContentsKind::Lettered => 2,
                    ContentsKind::TopNumbered | ContentsKind::Dotted(_) => 3,
                }
            } else {
                match entry.kind {
                    ContentsKind::Chapter | ContentsKind::TopNumbered => 1,
                    ContentsKind::Dotted(depth) => depth,
                    ContentsKind::Lettered => {
                        if has_top_numbered {
                            2
                        } else {
                            1
                        }
                    }
                    ContentsKind::Subtema => 2,
                }
            };
            ContentsEntry {
                title: entry.title,
                level,
                printed: entry.printed,
            }
        })
        .collect()
}

/// The difference between a PDF page index and the page number printed on
/// it, found by looking each contents entry up among the body's lines: the
/// most common `pdf index − printed page` over the entries that match. A
/// book whose contents never match its body (or match too rarely to agree)
/// has no offset, and the contents outline is not used.
fn contents_offset(pages: &[String], entries: &[ContentsEntry]) -> Option<i64> {
    let mut pages_of: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (page, text) in pages.iter().enumerate() {
        if is_toc_page(text) {
            continue;
        }
        for raw in text.lines() {
            let line = plain_line(raw);
            if line.is_empty() || line.chars().count() > 120 {
                continue;
            }
            pages_of.entry(dedupe_key(&line)).or_default().push(page);
        }
    }
    let mut votes: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut matched = 0usize;
    for entry in entries {
        let Some(printed) = entry.printed else {
            continue;
        };
        let Some(found) = pages_of.get(&dedupe_key(&entry.title)) else {
            continue;
        };
        matched += 1;
        let mut seen = HashSet::new();
        for &page in found {
            let diff = i64::try_from(page).unwrap_or(i64::MAX) - i64::from(printed);
            if (-2..=80).contains(&diff) && seen.insert(diff) {
                *votes.entry(diff).or_default() += 1;
            }
        }
    }
    let (offset, count) = votes
        .into_iter()
        .max_by_key(|&(diff, count)| (count, -diff))?;
    (count >= 3 && count * 3 >= matched).then_some(offset)
}

/// The outline a table of contents gives, its printed pages moved onto PDF
/// pages. Empty when the book has no usable contents (fewer than three
/// entries or two chapters) or the printed pages cannot be placed.
#[must_use]
pub fn contents_nodes(pages: &[String]) -> Vec<OutlineNode> {
    let entries = contents_entries(pages);
    let chapters = entries.iter().filter(|e| e.level == 1).count();
    if entries.len() < 3 || chapters < 2 {
        return Vec::new();
    }
    let Some(offset) = contents_offset(pages, &entries) else {
        return Vec::new();
    };
    let last = i64::try_from(pages.len()).unwrap_or(i64::MAX) - 1;
    let mut seen: HashSet<(String, u32)> = HashSet::new();
    let mut nodes = Vec::new();
    for entry in entries {
        let Some(printed) = entry.printed else {
            continue;
        };
        let page = (i64::from(printed) + offset).clamp(0, last.max(0));
        if !seen.insert((dedupe_key(&entry.title), entry.level)) {
            continue;
        }
        let start = u32::try_from(page).unwrap_or(0);
        nodes.push(OutlineNode {
            title: entry.title,
            level: entry.level,
            start_page: start,
            end_page: start,
        });
    }
    nodes
}

/// A line with its digits removed, lower-cased: the same running header
/// carries a different page number on every page.
fn furniture_key(line: &str) -> String {
    let key: String = dedupe_key(line)
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect();
    key.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The lines that recur on three or more pages, by [`furniture_key`].
fn furniture_keys(pages: &[String]) -> HashSet<String> {
    let mut pages_of: std::collections::HashMap<String, HashSet<usize>> =
        std::collections::HashMap::new();
    for (page, text) in pages.iter().enumerate() {
        for line in text.lines() {
            let key = furniture_key(line.trim());
            if key.chars().count() >= 4 {
                pages_of.entry(key).or_default().insert(page);
            }
        }
    }
    pages_of
        .into_iter()
        .filter(|(_, on)| on.len() >= 3)
        .map(|(key, _)| key)
        .collect()
}

/// The kind of list marker a line opens with: a number ("3.") or a capital
/// letter ("B.").
#[derive(PartialEq, Eq)]
enum ListMarker {
    Number,
    Letter,
}

fn list_marker(line: &str) -> Option<ListMarker> {
    let first = line.split_whitespace().next()?;
    let mark = first
        .strip_suffix('.')
        .or_else(|| first.strip_suffix(')'))?;
    if !mark.is_empty() && mark.chars().all(|c| c.is_ascii_digit()) {
        return Some(ListMarker::Number);
    }
    let mut chars = mark.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(ListMarker::Letter),
        _ => None,
    }
}

/// True when the line at `index` is one item of a list: the nearest non-empty
/// line before or after it (two lines at most) opens with the same kind of
/// marker. A section heading is followed by prose; "1. Mobil mainan /
/// 2. Mistar" and "A. 10 N / B. 20 N" are materials and answer options.
fn in_a_list(lines: &[&str], index: usize) -> bool {
    let Some(kind) = list_marker(lines[index].trim()) else {
        return false;
    };
    let near = |range: &mut dyn Iterator<Item = usize>| {
        range
            .map(|i| lines[i].trim())
            .filter(|line| !line.is_empty())
            .take(1)
            .any(|line| list_marker(line).as_ref() == Some(&kind))
    };
    near(&mut (index.saturating_sub(2)..index).rev())
        || near(&mut (index + 1..(index + 3).min(lines.len())))
}

/// The title and level of one candidate line, if it looks like a heading.
fn heading_of(candidate: &str, lines: &[&str], index: usize) -> (Option<String>, Option<u32>) {
    // `Subtema` before the chapter words: it starts with "subtema", not "tema",
    // and it is a section *inside* a tema, not a chapter of its own.
    if let Some(body) = subtema_parts(candidate) {
        let mut title = clean_title(candidate);
        if body.is_empty()
            && let Some(following) = lines.get(index + 1).map(|line| line.trim())
            && !following.is_empty()
            && following.chars().count() < 80
            && following.chars().next().is_some_and(char::is_uppercase)
        {
            title = clean_title(&format!("{title} {following}"));
        }
        return (Some(title), Some(2));
    }
    if let Some(chapter) = chapter_parts(candidate) {
        let mut title = clean_title(candidate);
        // A bare "Chapter 3" often has its title on the next line, but not
        // when that line credits the opening picture ("Source: www...").
        if chapter.is_empty()
            && let Some(following) = lines.get(index + 1).map(|line| line.trim())
            && !following.is_empty()
            && !is_picture_credit(following)
            && !following.ends_with([':', '!', '?'])
            && following.chars().count() < 80
            && following.chars().next().is_some_and(char::is_uppercase)
        {
            title = clean_title(&format!("{title} {following}"));
        }
        return (Some(title), Some(1));
    }
    if let Some(number) = dotted_number(candidate) {
        let level = u32::try_from(number.split('.').count()).unwrap_or(1);
        return (Some(clean_title(candidate)), Some(level));
    }
    if let Some(body) = top_numbered_body(candidate)
        && body.chars().count() < 90
    {
        return (Some(clean_title(candidate)), Some(1));
    }
    // "A. Jenis tumbuhan": a lettered section, the schoolbook form of "4.2".
    if lettered_body(candidate).is_some() {
        return (Some(clean_title(candidate)), Some(2));
    }
    (None, None)
}

/// The text after the chapter word and number, when the line is a chapter
/// heading. One list for both languages: the Indonesian schoolbook words
/// (`BAB`, `Bab`, `Pelajaran`, `Tema`) and the English ones (`Chapter`, `Unit`,
/// `Part`), because a matcher that knows only one family finds no chapters in
/// the other family's books.
///
/// Both the word and its number must be whole tokens — the same `\b` the
/// tree arm's chapter regex requires — or prose would pass for a heading:
/// "Unit costs fell" is not `Unit <c>` any more than "Babi panggang" is
/// `BAB I`.
fn chapter_parts(candidate: &str) -> Option<String> {
    let lower = candidate.to_lowercase();
    let word = CHAPTER_WORDS
        .iter()
        .copied()
        .find(|word| lower.starts_with(word) && boundary_at(&lower, word.len()))?;
    let rest = lower[word.len()..].trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if !digits.is_empty() {
        if !boundary_at(rest, digits.len()) {
            return None;
        }
        let after = rest[digits.len()..].trim_start_matches(['.', ':', ' ']);
        return Some(after.to_string());
    }
    // Roman numerals: "Part II", "BAB IV".
    let roman: String = rest
        .chars()
        .take_while(|c| {
            matches!(
                c.to_ascii_lowercase(),
                'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'
            )
        })
        .collect();
    if roman.is_empty() || roman.len() > 4 || !boundary_at(rest, roman.len()) {
        return None;
    }
    // The roman numeral is ASCII, so this cut is on a char boundary. The
    // old `candidate[rest.len()..]` sliced the original line at the
    // remainder's length, which lands inside a multi-byte character on
    // lines like "Part II – Análisis" and panicked the ingest task.
    Some(
        rest[roman.len()..]
            .trim_start_matches(['.', ':', ' '])
            .to_string(),
    )
}

/// True when `at` is the end of `text` or the character there separates
/// words: a heading's word and number must be whole tokens.
fn boundary_at(text: &str, at: usize) -> bool {
    !text.is_char_boundary(at) || !text[at..].chars().next().is_some_and(char::is_alphanumeric)
}

/// The words that can open a chapter heading. `Subtema` is deliberately not
/// here — it is a section inside a `Tema`, and [`subtema_parts`] handles it.
const CHAPTER_WORDS: &[&str] = &["pelajaran", "chapter", "tema", "bab", "unit", "part"];

/// The text after "Subtema <n>", when the line is a subtema heading.
///
/// `Subtema` is handled apart from [`chapter_parts`] because it names a
/// section inside a `Tema`, not a chapter: it gets level 2.
fn subtema_parts(candidate: &str) -> Option<String> {
    let lower = candidate.to_lowercase();
    if !lower.starts_with("subtema") || !boundary_at(&lower, "subtema".len()) {
        return None;
    }
    let rest = lower["subtema".len()..].trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() || !boundary_at(rest, digits.len()) {
        return None;
    }
    Some(
        rest[digits.len()..]
            .trim_start_matches(['.', ':', ' '])
            .to_string(),
    )
}

/// The body of a lettered section heading ("A. Jenis tumbuhan").
///
/// The schoolbook form of "4.2": a single capital letter, a dot, and a short
/// title on the same line. The guards match [`top_numbered_body`]: the body
/// must be short and carry no sentence-ending dot, so a wrapped sentence
/// starting with "A. " is not taken for a heading.
fn lettered_body(candidate: &str) -> Option<&str> {
    let first = candidate.split_whitespace().next()?;
    let letter = first.strip_suffix('.')?;
    if letter.len() != 1 || !letter.chars().next().is_some_and(char::is_uppercase) {
        return None;
    }
    let rest = candidate[first.len()..].trim();
    let mut chars = rest.chars();
    let first_char = chars.next()?;
    if !first_char.is_uppercase() {
        return None;
    }
    let body: String = rest.chars().take(3).collect();
    if body.chars().count() < 3 || rest.contains('.') {
        return None;
    }
    Some(rest)
}

/// The dotted number at the start of a heading ("4.2", "2.1.1").
fn dotted_number(candidate: &str) -> Option<String> {
    let stripped = candidate
        .strip_prefix("section ")
        .or_else(|| candidate.strip_prefix("sec. "))
        .or_else(|| candidate.strip_prefix("Section "))
        .or_else(|| candidate.strip_prefix("Sec. "))
        .unwrap_or(candidate);
    let first = stripped.split_whitespace().next()?;
    let number = first.trim_end_matches('.');
    let parts: Vec<&str> = number.split('.').collect();
    if parts.len() < 2
        || !parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    // "2.900 kilometer" is a number with an Indonesian thousands separator,
    // not section 2.900: section numbers past the first part are short.
    if parts[1..].iter().any(|part| part.len() > 2) {
        return None;
    }
    // A dotted heading must have a title after the number.
    let rest = stripped[first.len()..].trim();
    if rest.is_empty() {
        return None;
    }
    Some(number.to_string())
}

/// The body of a top-level numbered heading ("3. Labour market developments").
fn top_numbered_body(candidate: &str) -> Option<&str> {
    let first = candidate.split_whitespace().next()?;
    let number = first.trim_end_matches('.');
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let rest = candidate[first.len()..].trim();
    let mut chars = rest.chars();
    let first_char = chars.next()?;
    if !first_char.is_uppercase() {
        return None;
    }
    // At least three characters of body, and no sentence-ending dot after them.
    let body: String = rest.chars().take(3).collect();
    if body.chars().count() < 3 || rest.contains('.') {
        return None;
    }
    Some(rest)
}

fn dedupe_key(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .collect::<String>()
        .trim()
        .to_string()
}

/// A table-of-contents line ends in a page number, often after dot leaders.
///
/// `is_toc_page`: enough contents-shaped lines on one page. The heading
/// fallback must skip these pages entirely, or every chapter is "discovered"
/// on the contents page that lists it and the outline reports the contents
/// page as the chapter's first page. Indonesian contents pages say
/// "Daftar Isi", English ones "Contents"; either name is enough when the
/// page also carries contents-shaped lines.
///
/// An unnamed page must also show TOC structure — either dot/ellipsis leaders
/// or mostly non-decreasing trailing page numbers — so numeric tables
/// (financial statements, statistical yearbooks) in the middle of a report are
/// not mistaken for a table of contents.
fn is_toc_page(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    let toc_matches: Vec<(u32, bool)> = lines
        .iter()
        .filter_map(|line| trailing_page_number(line))
        .collect();
    let toc_lines = toc_matches.len();
    if toc_lines < 3 {
        return false;
    }
    let top = lines
        .iter()
        .take(4)
        .map(|line| line.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let named = top.contains("contents") || top.contains("daftar isi");
    if named {
        return true;
    }
    if toc_lines * 2 < lines.len() {
        return false;
    }
    let dot_leaders = toc_matches
        .iter()
        .filter(|&&(_, has_dots)| has_dots)
        .count();
    dot_leaders >= 3 || mostly_non_decreasing(&toc_matches)
}

/// True when the extracted trailing page numbers are mostly non-decreasing
/// (real TOCs list pages in ascending order, whereas financial or statistical
/// table columns bounce up and down) and span more than one distinct page.
fn mostly_non_decreasing(nums: &[(u32, bool)]) -> bool {
    if nums.len() < 3 {
        return false;
    }
    let distinct: HashSet<u32> = nums.iter().map(|&(n, _)| n).collect();
    if distinct.len() < 2 {
        return false;
    }
    let pairs = nums.len() - 1;
    let in_order = nums.windows(2).filter(|w| w[1].0 >= w[0].0).count();
    in_order * 10 >= pairs * 7
}

/// Parse a contents-shaped trailing page number from a line, returning
/// `(page_number, has_dot_leader)`.
///
/// Rejects markdown table rows (`| ... |`) and multi-column numeric rows
/// (e.g. `"Total Assets 2994 3102"` or `"Aceh 12.4 56.8 92"`) unless an
/// explicit dot leader separates the title from the page number.
fn trailing_page_number(line: &str) -> Option<(u32, bool)> {
    let trimmed = line.trim();
    if trimmed.starts_with('|') || trimmed.ends_with('|') {
        return None;
    }
    let digits_len = trimmed
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .count();
    if digits_len == 0 || digits_len > 4 {
        return None;
    }
    let (raw, digits) = trimmed.split_at(trimmed.len() - digits_len);
    let page: u32 = digits.parse().ok()?;
    let before = raw.trim_end();
    let dot_leader = before.ends_with("...") || before.ends_with('…');
    if !dot_leader && !raw.ends_with(' ') && !raw.ends_with('\t') {
        return None;
    }
    let body = before.trim_end_matches(['.', '…', ' ', '\t']);
    if body.is_empty() || !body.chars().any(char::is_alphabetic) {
        return None;
    }
    if !dot_leader {
        let last_token = body.split_whitespace().last().unwrap_or("");
        let numeric_prev = last_token.chars().any(|c| c.is_ascii_digit())
            && !last_token.chars().any(char::is_alphabetic);
        if numeric_prev && chapter_parts(body).is_none() && subtema_parts(body).is_none() {
            return None;
        }
    }
    Some((page, dot_leader))
}

/// Fill in end pages: the page before the next node at the same or a higher
/// level starts, clamped to the last page.
///
/// A report whose bookmarks are all flat gives a chapter a one-page span,
/// because the very next bookmark is a subsection on the same page. A chapter's
/// real boundary is the next chapter heading, whatever the bookmark depth
/// claims, so that rule overrides the level rule when the title is a chapter
/// word — "Chapter", but also `BAB`, `Unit`, `Tema`, the schoolbook forms.
#[must_use]
pub fn finish_nodes(mut nodes: Vec<OutlineNode>, pages: u32) -> Vec<OutlineNode> {
    let last_page = pages.saturating_sub(1);
    for index in 0..nodes.len() {
        let mut end = last_page;
        for later in &nodes[index + 1..] {
            if later.level <= nodes[index].level {
                end = later.start_page.saturating_sub(1);
                break;
            }
        }
        nodes[index].end_page = end.max(nodes[index].start_page).min(last_page);
    }
    for index in 0..nodes.len() {
        if !kb_core::tree::is_chapter_node(&nodes[index].title) {
            continue;
        }
        for later in &nodes[index + 1..] {
            if kb_core::tree::is_chapter_node(&later.title)
                && later.start_page > nodes[index].start_page
            {
                nodes[index].end_page = later.start_page.saturating_sub(1);
                break;
            }
        }
    }
    nodes
}

/// Extract a PDF's outline: bookmarks first, then the book's own table of
/// contents, then numbered headings as the fallback.
#[must_use]
pub fn extract_outline(pdfium: &Pdfium, pdf_bytes: &[u8], pages: &[String]) -> Outline {
    let Ok(document) = pdfium.load_pdf_from_byte_slice(pdf_bytes, None) else {
        return Outline::empty(OutlineMethod::None);
    };
    let page_count = u32::try_from(document.pages().len()).unwrap_or(0);
    let bookmarks = bookmark_nodes(&document);
    if bookmarks_usable(&bookmarks) {
        return Outline {
            document_title: None,
            method: OutlineMethod::Bookmarks,
            nodes: finish_nodes(bookmarks, page_count),
        };
    }
    let (method, nodes) = text_outline(pages);
    if nodes.is_empty() {
        Outline::empty(OutlineMethod::None)
    } else {
        Outline {
            document_title: None,
            method,
            nodes: finish_nodes(nodes, page_count),
        }
    }
}

/// The outline read from the page texts: the document's contents page, or its
/// headings when they find more top-level sections than the contents page lists
/// (a contents page whose first entries have no number, or that OCR broke,
/// gives only the chapters after the break).
#[must_use]
pub fn text_outline(pages: &[String]) -> (OutlineMethod, Vec<OutlineNode>) {
    let contents = contents_nodes(pages);
    let headings = heading_nodes(pages);
    let top_level_count = |nodes: &[OutlineNode]| {
        let chapter_count = nodes
            .iter()
            .filter(|node| node.level == 1 && kb_core::tree::is_chapter_node(&node.title))
            .count();
        if chapter_count > 0 {
            chapter_count
        } else {
            nodes.iter().filter(|node| node.level == 1).count()
        }
    };
    let listed = contents.iter().filter(|node| node.level == 1).count();
    if !contents.is_empty() && listed >= top_level_count(&headings) {
        return (OutlineMethod::Contents, contents);
    }
    if headings.is_empty() {
        return (OutlineMethod::None, Vec::new());
    }
    (
        OutlineMethod::Headings,
        name_bare_chapters(headings, &contents),
    )
}

/// A chapter the headings know only as "Bab III" takes its name from the
/// contents page, where one exists.
fn name_bare_chapters(headings: Vec<OutlineNode>, contents: &[OutlineNode]) -> Vec<OutlineNode> {
    let named: std::collections::HashMap<u32, String> = contents
        .iter()
        .filter(|node| node.level == 1)
        .filter_map(|node| chapter_number(&node.title).map(|(_, n)| (n, node.title.clone())))
        .collect();
    headings
        .into_iter()
        .map(|mut node| {
            if node.level == 1
                && chapter_parts(&node.title).is_some_and(|rest| rest.trim().is_empty())
                && let Some((_, number)) = chapter_number(&node.title)
                && let Some(title) = named.get(&number)
            {
                node.title.clone_from(title);
            }
            node
        })
        .collect()
}

/// False for bookmarks that are not the document's outline. Some PDF exports
/// bookmark every page under its running header ("Bab 1 - Proses Bisnis" ten
/// times over), or dump figure and table captions onto page one with no real
/// section structure; the contents page or the headings are then the better
/// outline.
///
/// Statistical yearbooks and technical reports legitimately include `Tabel` /
/// `Table` / `Figure` bookmarks alongside their chapters, distributed across
/// distinct pages: those are kept as long as the PDF also has real top-level
/// sections and the caption bookmarks are not piled onto a few pages.
#[must_use]
pub fn bookmarks_usable(nodes: &[OutlineNode]) -> bool {
    if nodes.is_empty() {
        return false;
    }
    let total = nodes.len();
    let distinct = nodes
        .iter()
        .map(|node| (dedupe_key(&node.title), node.level))
        .collect::<HashSet<_>>()
        .len();
    let on_first_page = nodes.iter().filter(|node| node.start_page == 0).count();
    let is_caption = |node: &OutlineNode| {
        let lower = node.title.trim_start().to_lowercase();
        ["gambar ", "tabel ", "figure ", "table "]
            .iter()
            .any(|word| lower.starts_with(word))
    };
    let captions = nodes.iter().filter(|node| is_caption(node)).count();
    let caption_pages: HashSet<u32> = nodes
        .iter()
        .filter(|node| is_caption(node))
        .map(|node| node.start_page)
        .collect();
    let real_top_level = nodes
        .iter()
        .filter(|node| node.level == 1 && !is_caption(node))
        .count();
    // Repeats, a dump on page one, or unstructured caption noise: a few are an
    // export's quirks, a quarter of the bookmarks is not an outline.
    let noisy = |n: usize| n * 4 > total;
    let noisy_captions =
        noisy(captions) && (real_top_level < 2 || caption_pages.len() * 2 < captions);
    !(noisy(total - distinct) || noisy_captions || (total > 3 && noisy(on_first_page)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_roman_part_heading_with_accents_does_not_panic() {
        for line in [
            "Part II – Análisis económico",
            "Part IV: Información",
            "BAB IV Kewirausahaan",
        ] {
            assert!(chapter_parts(line).is_some(), "{line}");
        }
        assert_eq!(
            chapter_parts("Part II – Análisis").as_deref(),
            Some("– análisis")
        );
        // The number must be a whole token, as the tree arm's chapter regex
        // requires: "CIÓN" is not a roman numeral, and the old matcher read
        // "CI" as one. This used to pass for the wrong reason; rejecting it
        // is the same no-panic answer the test was written for.
        assert!(chapter_parts("Part CIÓN de la población").is_none());
        // Whole tokens both sides of the number: prose never passes.
        assert!(
            chapter_parts("Babi panggang enak sekali").is_none(),
            "babi is not BAB I"
        );
        assert!(chapter_parts("Unit costs fell in the quarter").is_none());
        assert!(chapter_parts("Tema utama dari laporan ini").is_none());
    }
    use crate::pdfium::get_pdfium;

    /// Build a minimal, valid PDF from object bodies. Offsets are computed, so
    /// the xref is correct without hand-counting bytes.
    fn pdf_of(objects: &[&str]) -> Vec<u8> {
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    /// Three blank pages and an outline: Chapter 1 (page 0) with 1.1 (page 1),
    /// then Chapter 2 (page 2).
    fn bookmarked_pdf() -> Vec<u8> {
        pdf_of(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Outlines /First 7 0 R /Last 9 0 R /Count 2 >>",
            "<< /Title (Chapter 1 Introduction) /Parent 6 0 R /Dest [3 0 R /Fit] /First 8 0 R /Last 8 0 R /Count 1 /Next 9 0 R >>",
            "<< /Title (1.1 Background) /Parent 7 0 R /Dest [4 0 R /Fit] >>",
            "<< /Title (Chapter 2 Findings (3F)) /Parent 6 0 R /Dest [5 0 R /Fit] >>",
        ])
    }

    #[test]
    fn bookmarks_become_nodes_with_zero_based_pages_and_end_pages() {
        let Ok(pdfium) = get_pdfium() else {
            eprintln!("Skipping bookmarks test: libpdfium not found");
            return;
        };
        let outline = extract_outline(pdfium, &bookmarked_pdf(), &[]);
        assert_eq!(outline.method, OutlineMethod::Bookmarks, "{outline:?}");
        let titles: Vec<&str> = outline.nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Chapter 1 Introduction",
                "1.1 Background",
                "Chapter 2 Findings"
            ]
        );
        let pages: Vec<(u32, u32)> = outline
            .nodes
            .iter()
            .map(|n| (n.start_page, n.end_page))
            .collect();
        assert_eq!(pages, vec![(0, 1), (1, 1), (2, 2)]);
        assert_eq!(outline.nodes[1].level, 2);
    }

    #[test]
    fn a_pdf_without_bookmarks_has_none_rather_than_an_empty_bookmark_outline() {
        let Ok(pdfium) = get_pdfium() else {
            eprintln!("Skipping test: libpdfium not found");
            return;
        };
        let outline = extract_outline(
            pdfium,
            crate::pdfium::MINIMAL_PDF_HELLO_WORLD,
            &["Hello World".to_string()],
        );
        assert_eq!(outline.method, OutlineMethod::None);
        assert!(outline.is_empty());
    }

    #[test]
    fn heading_fallback_finds_numbered_headings_and_skips_the_contents_page() {
        let pages = vec![
            "Contents\n1. Introduction .......... 1\n2. Methods .......... 2\n3. Results .......... 3"
                .to_string(),
            "1. Introduction\nSome body text that is not a heading.".to_string(),
            "2. Methods\n2.1 Sampling\nWe drew a sample.".to_string(),
            "Chapter 3 Results\nEverything worked.".to_string(),
        ];
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "1. Introduction",
                "2. Methods",
                "2.1 Sampling",
                "Chapter 3 Results"
            ]
        );
        assert_eq!(nodes[2].level, 2);
        assert_eq!(nodes[1].start_page, 2);

        let finished = finish_nodes(nodes, 4);
        // "2. Methods" is closed by the next level-1 heading on page 3.
        assert_eq!(finished[1].end_page, 2);
        assert_eq!(finished[3].end_page, 3);
    }

    #[test]
    fn ocr_noise_in_a_chaptered_schoolbook_does_not_become_chapters() {
        // What full-page OCR of a BSE IPA book gives: a running header with the
        // page number, a materials list, numbered steps, answer options and an
        // instruction line, around two real chapters and a lettered section.
        let mut pages =
            vec!["Bab 1 Gerak Benda\nPada bab ini kamu belajar tentang gerak.".to_string()];
        for n in 2..6 {
            let section = if n == 2 {
                "A. Gerak Lurus\nBenda bergerak lurus jika lintasannya lurus.\n"
            } else {
                "Benda yang bergerak memiliki kecepatan.\n"
            };
            pages.push(format!(
                "{n} Kelas VIII SMP/MTs Semester 1\n\
                 {section}\
                 1. Mobil mainan\n2. Mistar\n3. Ticker timer\n\
                 Perhatikan gambar berikut ini!\n\
                 A. 10 N\nB. 20 N\nC. 30 N"
            ));
        }
        pages.push("Bab 2 Gaya\nGaya adalah tarikan atau dorongan.".to_string());
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["Bab 1 Gerak Benda", "A. Gerak Lurus", "Bab 2 Gaya"]
        );
        assert_eq!(nodes[0].level, 1);
        assert_eq!(nodes[1].level, 2);
        assert_eq!(nodes[2].level, 1);
    }

    #[test]
    fn a_schoolbook_outline_comes_from_its_contents_page() {
        // An OCR'd BSE book: markdown headings, roman front matter, chapters
        // whose own pages are pictures, and printed page 1 on PDF page 4.
        let mut pages: Vec<String> = vec![String::new(); 4];
        pages[1] = "## Daftar Isi\n\
                    Kata Pengantar ... iii\n\
                    ## Bab 1 Gerak Benda\n\
                    A. Konsep Gerak ... 2\n\
                    1. Gerak Lurus ... 3\n\
                    Uji Kompetensi ... 5\n\
                    Bab 2 Gaya ... 6\n\
                    A. Jenis Gaya ... 7\n\
                    1. Gaya Gesek ... 8"
            .to_string();
        for printed in 1..=9 {
            let body = match printed {
                2 => "## A. Konsep Gerak\nBenda bergerak.",
                3 => "1. Gerak Lurus\nLintasannya lurus.",
                7 => "## A. Jenis Gaya\nAda banyak gaya.",
                8 => "## 1. Gaya Gesek\nGesekan memperlambat.",
                _ => "Isi buku.",
            };
            pages.push(format!("{printed} Ilmu Pengetahuan Alam\n{body}"));
        }
        let nodes = contents_nodes(&pages);
        let got: Vec<(&str, u32, u32)> = nodes
            .iter()
            .map(|n| (n.title.as_str(), n.level, n.start_page))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Bab 1 Gerak Benda", 1, 5),
                ("A. Konsep Gerak", 2, 5),
                ("1. Gerak Lurus", 3, 6),
                ("Bab 2 Gaya", 1, 9),
                ("A. Jenis Gaya", 2, 10),
                ("1. Gaya Gesek", 3, 11),
            ]
        );
    }

    #[test]
    fn a_contents_line_gives_its_page_with_or_without_a_space_before_the_leader() {
        assert_eq!(
            split_page_number("A. Konsep Vektor...3"),
            ("A. Konsep Vektor".to_string(), Some(Some(3)))
        );
        assert_eq!(
            split_page_number("Bab 3 DINAMIKA GERAK PARTIKEL ...63"),
            ("Bab 3 DINAMIKA GERAK PARTIKEL".to_string(), Some(Some(63)))
        );
        assert_eq!(
            split_page_number("2. Gaya ........................ 10"),
            ("2. Gaya".to_string(), Some(Some(10)))
        );
        assert_eq!(
            split_page_number("Kata Pengantar...iii"),
            ("Kata Pengantar".to_string(), Some(None))
        );
        assert_eq!(split_page_number("## Bab 1 VEKTOR").1, None);
        assert_eq!(split_page_number("Bab 2 Kimia").1, None);
    }

    #[test]
    fn markdown_heading_marks_do_not_hide_a_chapter() {
        let pages = vec!["## BAB 2\nKINEMATIKA\nGerak benda.".to_string()];
        let nodes = heading_nodes(&pages);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].title, "BAB 2 KINEMATIKA");
    }

    #[test]
    fn a_numbered_list_item_is_not_a_heading_even_without_chapters() {
        let pages = vec!["Alat dan bahan\n1. Mobil mainan\n2. Mistar\nLangkah kerja".to_string()];
        assert!(heading_nodes(&pages).is_empty());
    }

    #[test]
    fn a_repeated_heading_is_kept_once_at_the_higher_level() {
        let pages = vec![
            "4.2 Leave entitlement\ntext".to_string(),
            "4.2 Leave entitlement\ntext again".to_string(),
        ];
        let nodes = heading_nodes(&pages);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].start_page, 0);
    }

    #[test]
    fn a_sentence_with_a_leading_number_is_not_a_heading() {
        let pages = vec!["3. This is a sentence that ends with a full stop.".to_string()];
        assert!(heading_nodes(&pages).is_empty());
    }

    #[test]
    fn a_bare_chapter_line_takes_its_title_from_the_next_line() {
        let pages = vec!["Chapter 4\nSocial policy\nBody".to_string()];
        let nodes = heading_nodes(&pages);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].title, "Chapter 4 Social policy");
        assert_eq!(nodes[0].level, 1);
    }

    #[test]
    fn indonesian_chapter_headings_are_found_at_both_numberings() {
        // Roman, the schoolbook form: BAB IV with its title on the next line.
        let pages = vec!["BAB IV\nKEWIRAUSAHAAN\nEkonomi adalah…".to_string()];
        let nodes = heading_nodes(&pages);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].title, "BAB IV KEWIRAUSAHAAN");
        assert_eq!(nodes[0].level, 1);
        assert_eq!(nodes[0].start_page, 0);

        // Digits, with the title on the same line.
        let pages = vec!["Bab 2 Keragaman Makhluk Hidup\nKeanekaragaman…".to_string()];
        let nodes = heading_nodes(&pages);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].title, "Bab 2 Keragaman Makhluk Hidup");

        // The rest of the curriculum vocabulary, both languages.
        for line in [
            "Pelajaran 5 Peristiwa Sekitarku",
            "Tema 2 Bermain di Lingkunganku",
            "Chapter 1 My Family",
            "Unit 3 Things Around Me",
        ] {
            let nodes = heading_nodes(&[format!("{line}\nbody").to_string()]);
            assert_eq!(nodes.len(), 1, "{line} should be one chapter heading");
            assert_eq!(nodes[0].level, 1, "{line}");
        }
    }

    #[test]
    fn subtema_and_lettered_lines_are_sections_not_chapters() {
        let pages = vec![
            "Tema 3 Kurang Lebih\nbody".to_string(),
            "Subtema 1 Kebutuhanku\nbody".to_string(),
            "A. Jenis tumbuhan di sekitar kita\nbody".to_string(),
            "B. Cara merawat tanaman\nbody".to_string(),
        ];
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Tema 3 Kurang Lebih",
                "Subtema 1 Kebutuhanku",
                "A. Jenis tumbuhan di sekitar kita",
                "B. Cara merawat tanaman"
            ]
        );
        assert_eq!(nodes[0].level, 1);
        assert!(nodes[1..].iter().all(|n| n.level == 2));
    }

    #[test]
    fn a_sentence_starting_with_a_letter_and_dot_is_not_a_heading() {
        let pages = vec![
            // Too many words and it ends with a dot: prose.
            "A. Listen to your teacher and repeat after the recording, then answer.".to_string(),
        ];
        assert!(heading_nodes(&pages).is_empty());
    }

    #[test]
    fn an_indonesian_contents_page_is_ignored_not_indexed() {
        // The contents page lists every chapter with a page number; the
        // chapters themselves start later. The outline must report the page
        // each chapter starts on, never the contents page.
        let toc = "Daftar Isi\n\
                   BAB I Kewirausahaan .......... 5\n\
                   BAB II Pasar dan Uang .......... 25\n\
                   BAB III Dana dan Pinjaman .......... 45";
        let pages = vec![
            toc.to_string(),
            "Pengantar\nBuku ini membahas ekonomi.".to_string(),
            "BAB I\nKEWIRAUSAHAAN\nWirausaha adalah orang berjiwa…".to_string(),
            "BAB II\nPASAR DAN UANG\nPasar adalah tempat bertemunya…".to_string(),
        ];
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["BAB I KEWIRAUSAHAAN", "BAB II PASAR DAN UANG"],
            "the contents page produced no headings of its own"
        );
        assert_eq!(
            nodes[0].start_page, 2,
            "chapter I starts on page 2, not on the contents page"
        );
        assert_eq!(nodes[1].start_page, 3);

        let finished = finish_nodes(nodes, 4);
        assert_eq!(
            finished[0].end_page, 2,
            "chapter I closes where chapter II starts"
        );
        assert_eq!(finished[1].end_page, 3);
    }

    #[test]
    fn repeated_activity_templates_do_not_become_headings() {
        // The Kelas 7 English book repeats this activity shape on almost
        // every page. The chapter headings are what the outline should find.
        let mut pages: Vec<String> =
            vec!["Unit 2 Things Around Me\nHere are what we will do.".to_string()];
        for i in 0..3 {
            pages.push(format!(
                "Bagas BENI Here are what we will do. First, we will read the text. \
                 Second, we will discuss {i}.\nThis is page {}.",
                i + 1
            ));
        }
        pages.push("Unit 3 My Family\nHere are what we will do.".to_string());
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, vec!["Unit 2 Things Around Me", "Unit 3 My Family"]);
    }

    #[test]
    fn a_flat_outline_still_closes_a_bab_at_the_next_bab() {
        // Every bookmark flat at level 1: the level rule would close BAB I on
        // its own page, because the very next bookmark is a section. The
        // chapter-word rule overrides that — a BAB ends where the next BAB
        // starts, and "A." is not a chapter word.
        let nodes = vec![
            OutlineNode {
                title: "BAB I Kewirausahaan".into(),
                level: 1,
                start_page: 3,
                end_page: 3,
            },
            OutlineNode {
                title: "A. Pengertian".into(),
                level: 1,
                start_page: 3,
                end_page: 3,
            },
            OutlineNode {
                title: "BAB II Pasar".into(),
                level: 1,
                start_page: 20,
                end_page: 20,
            },
        ];
        let finished = finish_nodes(nodes, 30);
        assert_eq!(
            finished[0].end_page, 19,
            "BAB I runs to the page before BAB II, not to its own first page"
        );
        assert_eq!(
            finished[1].end_page, 19,
            "the level rule still governs the section"
        );
        assert_eq!(finished[2].end_page, 29);
    }

    #[test]
    fn clean_title_collapses_space_and_drops_a_footnote_marker() {
        assert_eq!(
            clean_title("  Chapter   2   Findings (3F) "),
            "Chapter 2 Findings"
        );
        // Same rule as the prototype: a trailing parenthesised number is a footnote
        // marker, even when it reads like a year.
        assert_eq!(clean_title("4.2 Leave (2024)"), "4.2 Leave");
    }

    #[test]
    fn a_flat_outline_still_closes_a_chapter_at_the_next_chapter() {
        let nodes = vec![
            OutlineNode {
                title: "Chapter 1 Introduction".into(),
                level: 1,
                start_page: 0,
                end_page: 0,
            },
            OutlineNode {
                title: "1.1 Background".into(),
                level: 2,
                start_page: 0,
                end_page: 0,
            },
            OutlineNode {
                title: "Chapter 2 Findings".into(),
                level: 1,
                start_page: 5,
                end_page: 5,
            },
        ];
        let finished = finish_nodes(nodes, 10);
        assert_eq!(finished[0].end_page, 4);
        assert_eq!(finished[2].end_page, 9);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod bench {
    use super::*;
    use crate::pdfium::get_pdfium;
    use std::time::Instant;

    fn pdf_of(objects: &[String]) -> Vec<u8> {
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    #[test]
    #[ignore = "manual outline-cost measurement, not a gate"]
    fn measure_outline_cost_on_a_2000_page_pdf() {
        let Ok(pdfium) = get_pdfium() else {
            return;
        };
        let pages = 2000usize;
        let mut objects: Vec<String> = Vec::new();
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", i + 3)).collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        ));
        for _ in 0..pages {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {} 0 R >> >> /Contents {} 0 R >>",
                pages + 3,
                pages + 4
            ));
        }
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        let body = "BT /F1 12 Tf 72 720 Td (2.1 Labour market developments) Tj ET";
        objects.push(format!(
            "<< /Length {} >>\nstream\n{body}\nendstream",
            body.len()
        ));
        let bytes = pdf_of(&objects);
        let started = Instant::now();
        let result = crate::pdfium::extract_pdf_text_layer(pdfium, &bytes).unwrap();
        let total = started.elapsed();
        let page_texts: Vec<String> = result
            .page_map
            .as_ref()
            .unwrap()
            .iter()
            .map(|p| p.text.clone())
            .collect();
        let started = Instant::now();
        let outline = extract_outline(pdfium, &bytes, &page_texts);
        let added = started.elapsed();
        println!(
            "pages={pages} text+outline={total:?} outline_alone={added:?} method={:?} nodes={}",
            outline.method,
            outline.nodes.len()
        );
    }

    fn book(pages: &[&str]) -> Vec<String> {
        pages.iter().map(|page| (*page).to_string()).collect()
    }

    fn chapters(nodes: &[OutlineNode]) -> Vec<(String, u32)> {
        nodes
            .iter()
            .filter(|node| node.level == 1)
            .map(|node| (node.title.clone(), node.start_page))
            .collect()
    }

    /// Chapter openers, then a running header with the page number on every
    /// later page of the chapter.
    fn running_header_book() -> Vec<String> {
        let mut pages = vec!["Kata Pengantar\nBuku ini disusun untuk siswa.".to_string()];
        for (number, name) in [(1, "Mengubah Bentuk Energi"), (2, "Gaya di Sekitar Kita")] {
            pages.push(format!(
                "Bab {number}\n{name}\nTujuan pembelajaran bab ini adalah memahami."
            ));
            for printed in 0..5 {
                pages.push(format!(
                    "Bab {number} | {name} {}\nIsi materi pada halaman ini panjang sekali.",
                    10 * number + printed
                ));
            }
        }
        pages
    }

    #[test]
    fn a_running_header_is_one_chapter_without_its_page_number() {
        let nodes = heading_nodes(&running_header_book());
        assert_eq!(
            chapters(&nodes),
            vec![
                ("Bab 1 | Mengubah Bentuk Energi".to_string(), 1),
                ("Bab 2 | Gaya di Sekitar Kita".to_string(), 7),
            ]
        );
    }

    #[test]
    fn an_overview_page_naming_several_chapters_is_not_where_they_start() {
        let mut pages = running_header_book();
        pages.insert(1, "Peta Konsep\nBab 1 Energi\nBab 2 Gaya".to_string());
        let nodes = heading_nodes(&pages);
        let starts: Vec<u32> = chapters(&nodes).iter().map(|(_, page)| *page).collect();
        assert_eq!(starts, vec![2, 8]);
    }

    #[test]
    fn a_chapter_mentioned_before_the_first_one_is_a_reference() {
        let mut pages = running_header_book();
        pages.insert(
            1,
            "Pengantar\nBab 5\nakan membahas hal lain nanti".to_string(),
        );
        let nodes = heading_nodes(&pages);
        let titles: Vec<String> = chapters(&nodes).into_iter().map(|(t, _)| t).collect();
        assert_eq!(titles.len(), 2, "{titles:?}");
        assert!(titles.iter().all(|t| !t.starts_with("Bab 5")));
    }

    #[test]
    fn a_rubric_under_every_chapter_number_does_not_name_a_chapter() {
        let mut pages = Vec::new();
        for number in 1..=3 {
            pages.push(format!("Bab {number}\nTujuan Pembelajaran\nSetelah mempelajari bab ini kalian dapat menjelaskan."));
            pages.push("Isi materi yang panjang.".to_string());
        }
        let nodes = heading_nodes(&book(&pages.iter().map(String::as_str).collect::<Vec<_>>()));
        let titles: Vec<String> = chapters(&nodes).into_iter().map(|(t, _)| t).collect();
        assert_eq!(titles, vec!["Bab 1", "Bab 2", "Bab 3"]);
    }

    #[test]
    fn a_thousands_separator_is_not_a_section_number() {
        assert_eq!(dotted_number("2.900 kilometer. Peningkatan tekanan"), None);
        assert_eq!(
            dotted_number("4.2 Leave entitlement"),
            Some("4.2".to_string())
        );
    }

    #[test]
    fn numbered_lists_that_restart_are_not_chapters() {
        let pages = book(&[
            "1. Al-Karim\nAllah Maha Mulia dan memberi tanpa diminta oleh hamba.",
            "1. Wearpack\nPakaian kerja yang menutup seluruh badan pekerja.",
            "1. Doa\nKegiatan dimulai dengan doa bersama di kelas pagi.",
        ]);
        assert!(heading_nodes(&pages).iter().all(|node| node.level != 1));
    }

    #[test]
    fn a_line_that_introduces_a_list_is_not_a_chapter() {
        let pages = book(&[
            "Bab 5 terdiri atas empat subbab, yaitu:\nA. Satu",
            "Bab 1\nSource: www.example.com\nIsi bab pertama.",
        ]);
        let titles: Vec<String> = heading_nodes(&pages)
            .into_iter()
            .filter(|node| node.level == 1)
            .map(|node| node.title)
            .collect();
        assert!(
            titles
                .iter()
                .all(|t| !t.contains("yaitu") && !t.contains("Source")),
            "{titles:?}"
        );
    }

    #[test]
    fn bookmarks_on_every_page_or_on_page_one_are_not_an_outline() {
        let node = |title: &str, page: u32| OutlineNode {
            title: title.to_string(),
            level: 1,
            start_page: page,
            end_page: page,
        };
        let real = vec![
            node("Bab 1 Vektor", 4),
            node("Bab 2 Gaya", 30),
            node("Bab 3 Usaha", 60),
        ];
        assert!(bookmarks_usable(&real));
        let per_page: Vec<OutlineNode> = (4..12)
            .map(|page| node("Bab 1 - Proses Bisnis", page))
            .collect();
        assert!(!bookmarks_usable(&per_page));
        let captions = vec![
            node("Tabel 1.1 Contoh", 0),
            node("Tabel 3.1 Dokumen", 0),
            node("Kata Pengantar", 0),
            node("Bab 1 Logistik", 12),
        ];
        assert!(!bookmarks_usable(&captions));
        assert!(!bookmarks_usable(&[]));
    }

    #[test]
    fn a_bare_chapter_takes_its_name_from_the_contents_page() {
        let node = |title: &str, page: u32| OutlineNode {
            title: title.to_string(),
            level: 1,
            start_page: page,
            end_page: page,
        };
        let headings = vec![
            node("Bab I", 8),
            node("Bab II Perilaku", 38),
            node("Bab III", 59),
        ];
        let contents = vec![
            node("Bab I Pembinaan Diri", 12),
            node("Bab II Perilaku Bakti", 42),
        ];
        let named = name_bare_chapters(headings, &contents);
        let titles: Vec<&str> = named.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["Bab I Pembinaan Diri", "Bab II Perilaku", "Bab III"]
        );
        // The headings keep their pages: the contents only lends a name.
        assert_eq!(named[0].start_page, 8);
    }

    #[test]
    fn roman_numerals_are_read() {
        assert_eq!(roman_value("iv"), Some(4));
        assert_eq!(roman_value("xii"), Some(12));
        assert_eq!(roman_value("abc"), None);
        assert_eq!(chapter_number("BAB IV Ajaran"), Some(("bab", 4)));
        assert_eq!(chapter_number("Unit 2 | Social Media"), Some(("unit", 2)));
    }

    #[test]
    fn statistical_report_bookmarks_with_tables_are_kept() {
        let node = |title: &str, level: u32, page: u32| OutlineNode {
            title: title.to_string(),
            level,
            start_page: page,
            end_page: page,
        };
        // A BPS-style yearbook: real chapters at level 1 plus many Tabel
        // bookmarks spread across distinct pages.
        let bps = vec![
            node("1. Geografi dan Iklim", 1, 10),
            node("Tabel 1.1 Luas Daerah", 2, 12),
            node("Tabel 1.2 Tinggi Wilayah", 2, 15),
            node("2. Pemerintahan", 1, 30),
            node("Tabel 2.1 Jumlah Kecamatan", 2, 32),
            node("Tabel 2.2 Pegawai Negeri", 2, 38),
            node("3. Penduduk", 1, 60),
            node("Tabel 3.1 Kepadatan Penduduk", 2, 63),
            node("Tabel 3.2 Laju Pertumbuhan", 2, 68),
        ];
        assert!(bookmarks_usable(&bps));

        // Broken export: captions piled onto the same pages even with chapters.
        let piled = vec![
            node("Bab 1 Pendahuluan", 1, 4),
            node("Bab 2 Isi", 1, 20),
            node("Gambar 1.1", 2, 5),
            node("Gambar 1.2", 2, 5),
            node("Gambar 1.3", 2, 5),
            node("Gambar 1.4", 2, 5),
        ];
        assert!(!bookmarks_usable(&piled));

        // Broken export: only captions, no real top-level sections.
        let caption_only = vec![
            node("Figure 1 Architecture", 1, 2),
            node("Figure 2 Latency", 1, 5),
            node("Table 1 Summary", 1, 8),
            node("Table 2 Ablation", 1, 11),
        ];
        assert!(!bookmarks_usable(&caption_only));
    }

    #[test]
    fn financial_and_statistical_tables_are_not_mistaken_for_toc_pages() {
        // Multi-column financial statement & non-monotonic numeric table must
        // never be classified as TOC pages and skipped by heading extraction.
        let pages = vec![
            "1. Financial Position\n\
             Cash and cash equivalents 2994 3102\n\
             Short-term investments 3522 2810\n\
             Accounts receivable 1341 1905\n\
             Inventories 728 650\n\
             Other current assets 3283 2940"
                .to_string(),
            "2. Regional Breakdown\n\
             Aceh 412\n\
             Sumatera Utara 1890\n\
             Sumatera Barat 530\n\
             Riau 910\n\
             Jambi 215"
                .to_string(),
            "3. Markdown Table\n\
             | Province | 2023 | 2024 |\n\
             | --- | --- | --- |\n\
             | Aceh | 10 | 12 |\n\
             | Bali | 20 | 25 |\n\
             | Papua | 30 | 31 |"
                .to_string(),
        ];
        for page in &pages {
            assert!(
                !is_toc_page(page),
                "table page misclassified as TOC:\n{page}"
            );
        }
        let nodes = heading_nodes(&pages);
        let titles: Vec<&str> = nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "1. Financial Position",
                "2. Regional Breakdown",
                "3. Markdown Table"
            ]
        );
    }

    #[test]
    fn a_numbered_report_outline_comes_from_its_contents_page() {
        // A technical report / SOP without Bab/Chapter words: numbered top-level
        // sections and dotted subsections in its Contents page.
        let mut pages: Vec<String> = vec![String::new(); 2];
        pages[1] = "Table of Contents\n\
                    Executive Summary ... ii\n\
                    1. Introduction ... 1\n\
                    1.1 Scope ... 2\n\
                    2. Architecture ... 4\n\
                    2.1 Storage Engine ... 5\n\
                    3. Deployment ... 7"
            .to_string();
        for printed in 1..=7 {
            let body = match printed {
                1 => "1. Introduction\nOverview of the platform.",
                2 => "1.1 Scope\nWhat this document covers.",
                4 => "2. Architecture\nSystem components.",
                5 => "2.1 Storage Engine\nHow chunks are stored.",
                7 => "3. Deployment\nProduction rollout.",
                _ => "Details.",
            };
            pages.push(body.to_string());
        }
        let (method, nodes) = text_outline(&pages);
        assert_eq!(method, OutlineMethod::Contents);
        let got: Vec<(&str, u32, u32)> = nodes
            .iter()
            .map(|n| (n.title.as_str(), n.level, n.start_page))
            .collect();
        assert_eq!(
            got,
            vec![
                ("1. Introduction", 1, 2),
                ("1.1 Scope", 2, 3),
                ("2. Architecture", 1, 5),
                ("2.1 Storage Engine", 2, 6),
                ("3. Deployment", 1, 8),
            ]
        );
    }

    #[test]
    fn an_indonesian_regulation_extracts_bab_chapters_cleanly() {
        let pages = vec![
            "UNDANG-UNDANG REPUBLIK INDONESIA\n\
             BAB I\n\
             KETENTUAN UMUM\n\
             Pasal 1\n\
             Dalam Undang-Undang ini yang dimaksud dengan:\n\
             1. Sistem adalah perangkat unsur yang teratur.\n\
             2. Data adalah catatan atas kumpulan fakta."
                .to_string(),
            "BAB II\n\
             RUANG LINGKUP\n\
             Pasal 2\n\
             Ketentuan ini berlaku bagi seluruh penyelenggara."
                .to_string(),
            "BAB III\n\
             KETENTUAN PENUTUP\n\
             Pasal 3\n\
             Undang-Undang ini mulai berlaku pada tanggal diundangkan."
                .to_string(),
        ];
        let (method, nodes) = text_outline(&pages);
        assert_eq!(method, OutlineMethod::Headings);
        let got: Vec<(&str, u32, u32)> = nodes
            .iter()
            .filter(|n| n.level == 1)
            .map(|n| (n.title.as_str(), n.level, n.start_page))
            .collect();
        assert_eq!(
            got,
            vec![
                ("BAB I KETENTUAN UMUM", 1, 0),
                ("BAB II RUANG LINGKUP", 1, 1),
                ("BAB III KETENTUAN PENUTUP", 1, 2),
            ]
        );
    }
}
