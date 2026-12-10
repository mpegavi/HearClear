/// Live wanted stars from the game, when that read is available.
///
/// `None` means the level could not be read. The police card then keeps its
/// idle timeout. A future game-thread read can return `Some(0)` to close the
/// card, or `Some(1..=6)` to hold it open. Calling the game's wanted native
/// from this audio thread is not safe, so the read stays unavailable.
pub fn player_stars() -> Option<u8> {
    None
}
