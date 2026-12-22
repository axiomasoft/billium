SELECT cursor_seq,open_ar,unapplied_cash,open_exposure FROM billium_balance_checkpoint
WHERE currency=$1 AND cursor_seq <= $2 ORDER BY cursor_seq DESC LIMIT 1
