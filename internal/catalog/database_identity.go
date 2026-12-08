package catalog

import (
	"context"
	"crypto/sha256"
	"encoding/hex"

	"github.com/jackc/pgx/v5"
)

func databaseIdentity(ctx context.Context, tx pgx.Tx, database string) string {
	// An unprivileged user may not be allowed to execute pg_control_system.
	// A savepoint lets the regular catalog capture proceed in that case.
	probe, err := tx.Begin(ctx)
	if err != nil {
		return ""
	}
	defer func() { _ = probe.Rollback(ctx) }()
	var systemID, databaseOID string
	if err := probe.QueryRow(ctx, `
		SELECT control.system_identifier::text, db.oid::text
		FROM pg_catalog.pg_control_system() AS control
		CROSS JOIN pg_catalog.pg_database AS db
		WHERE db.datname = $1`, database).Scan(&systemID, &databaseOID); err != nil {
		return ""
	}
	if err := probe.Commit(ctx); err != nil {
		return ""
	}
	identity := sha256.Sum256([]byte(systemID + ":" + databaseOID))
	return hex.EncodeToString(identity[:])
}
