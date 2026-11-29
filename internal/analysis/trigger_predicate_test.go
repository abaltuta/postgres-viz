package analysis

import "testing"

func TestWholeTriggerRowExpressions(t *testing.T) {
	p := parser{ctx: t.Context()}
	defer p.close()
	for sql, want := range map[string]bool{
		"OLD IS DISTINCT FROM NEW":                            true,
		"to_jsonb(NEW.*) IS NOT NULL":                         true,
		"(NEW.*).value > 0":                                   false,
		"NEW.\"*\" > 0":                                       false,
		"(NEW).values[jsonb_array_length(to_jsonb(OLD))] > 0": true,
	} {
		tree, err := p.parse("SELECT "+sql, false)
		if err != nil {
			t.Fatal(err)
		}
		if got := usesTriggerRow(tree); got != want {
			t.Errorf("%q consumes whole row: %v, want %v", sql, got, want)
		}
	}
}
