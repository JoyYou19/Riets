//! Phrase positions: whether terms stand next to each other, and how close.

use core_index::posting::cursor::TermCursor;
use core_index::types::{position_span, position_start};
use core_timing::timed;

//phrase const
pub(super) const OUT_OF_ORDER: f32 = 0.8;

#[timed(search)]
pub(crate) fn phrase_matches(position_lists: &[&[u32]], offsets: &[u32]) -> bool {
    let Some((first, rest)) = position_lists.split_first() else {
        return false;
    };

    'starts: for &encoded in *first {
        let mut next = position_start(encoded) + position_span(encoded);
        for (positions, pair) in rest.iter().zip(offsets.windows(2)) {
            // query words dropped between these two (stopwords) left the same gap in the document
            let gap = match pair {
                [previous, current] => current.saturating_sub(*previous).saturating_sub(1),
                _ => 0,
            };
            let want = next + gap;
            let at = positions.partition_point(|&p| position_start(p) < want);
            match positions.get(at) {
                Some(&p) if position_start(p) == want => {
                    next = want + position_span(p);
                }
                _ => {
                    continue 'starts;
                }
            }
        }
        return true;
    }
    false
}

/// Smallest span (last - first + 1) holding at least one position from every list. Each list
/// must be sorted; `None` when a list is empty.
pub(super) fn min_cover_span(lists: &[&[u32]]) -> Option<u32> {
    if lists.is_empty() || lists.iter().any(|list| list.is_empty()) {
        return None;
    }
    let mut events: Vec<(u32, usize)> = lists
        .iter()
        .enumerate()
        .flat_map(|(word, positions)| {
            positions
                .iter()
                .map(move |&position| (position_start(position), word))
        })
        .collect();
    events.sort_unstable();

    let mut counts = vec![0u32; lists.len()];
    let mut covered = 0usize;
    let mut best: Option<u32> = None;
    let mut left = 0usize;

    for &(right_pos, word) in &events {
        let Some(count) = counts.get_mut(word) else {
            continue;
        };
        if *count == 0 {
            covered += 1;
        }
        *count += 1;

        // shrink from the left while the window still holds every word
        while covered == lists.len() {
            let Some(&(left_pos, leaving)) = events.get(left) else {
                break;
            };
            let span = right_pos - left_pos + 1;
            best = Some(best.map_or(span, |known| known.min(span)));
            if let Some(count) = counts.get_mut(leaving) {
                *count -= 1;
                if *count == 0 {
                    covered -= 1;
                }
            }
            left += 1;
        }
    }
    best
}

/// Whether the words, all on the same document, form the phrase somewhere in it.
pub(super) fn phrase_here(cursors: &mut [TermCursor<'_>], offsets: &[u32]) -> bool {
    let Some((head, rest)) = cursors.split_first_mut() else {
        return false;
    };
    while let Some(start_pos) = head.current_position() {
        let mut next = position_start(start_pos) + position_span(start_pos);
        let mut previous = offsets.first().copied().unwrap_or(0);
        let mut ok = true;

        for (cursor, &offset) in rest.iter_mut().zip(offsets.iter().skip(1)) {
            let gap = offset.saturating_sub(previous).saturating_sub(1);
            previous = offset;
            let want = next + gap;

            if !cursor.advance_to_position(want).unwrap_or(false) {
                ok = false;
                break;
            }
            let Some(pos) = cursor.current_position() else {
                ok = false;
                break;
            };
            if position_start(pos) != want {
                ok = false;
                break;
            }
            next = want + position_span(pos);
        }

        if ok {
            return true;
        }
        if !head
            .advance_to_position(position_start(start_pos) + 1)
            .unwrap_or(false)
        {
            return false;
        }
    }
    false
}
