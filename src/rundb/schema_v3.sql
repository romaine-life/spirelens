
ALTER TABLE recordings ADD COLUMN taken_over_from_game_start_time INTEGER;
ALTER TABLE recordings ADD COLUMN taken_over_at_floor INTEGER;
ALTER TABLE spirelens_runs ADD COLUMN taken_over_from_game_start_time INTEGER;
ALTER TABLE spirelens_runs ADD COLUMN taken_over_at_floor INTEGER;
