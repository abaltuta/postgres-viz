package analysis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sync"
	"time"

	"postgres-viz/internal/pgquery"
	pgqueryparser "postgres-viz/internal/pgquery/parser"
)

type request struct {
	Version     int
	PL          bool
	Assignment  bool
	ScanColumns bool
	SQL         string
}
type response struct {
	Tree  json.RawMessage
	Error string
}

const maxReusableTreeSize = 64 << 10
const parserCacheEnv = "PGVIZ_PARSER_CACHE"

// Worker serves parse requests until its parent's stdin closes.
func Worker() error {
	initParser := sync.OnceFunc(func() { pgqueryparser.Init(parserCompilationCache()) })
	in, out := json.NewDecoder(os.Stdin), json.NewEncoder(os.Stdout)
	for {
		var req request
		if err := in.Decode(&req); err != nil {
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
		initParser()
		var raw string
		var err error
		if req.ScanColumns {
			raw, err = columnTokens(req.SQL)
		} else if req.Assignment {
			raw, err = parseAssignment(req.SQL)
		} else if req.PL {
			raw, err = pgquery.ParsePlPgSqlToJSON(req.SQL)
			if err != nil && supports(req.Version, 18) {
				raw, err = modernPL(req.SQL, req.Version, err)
			}
		} else {
			raw, err = pgquery.ParseToJSON(req.SQL)
			if err != nil && supports(req.Version, 18) {
				raw, err = modernSQL(req.SQL, req.Version, err)
			}
		}
		var res response
		if err != nil {
			res.Error = err.Error()
		} else {
			res.Tree = json.RawMessage(raw)
		}
		if err := out.Encode(res); err != nil {
			return err
		}
	}
}

type parser struct {
	ctx     context.Context
	cmd     *exec.Cmd
	in      io.WriteCloser
	enc     *json.Encoder
	dec     *json.Decoder
	tree    json.RawMessage
	count   int
	version int
	noCache bool
}

func (p *parser) start() error {
	// Give startup one deadline even if a failed cache read requires a fresh
	// process. The usual per-query limit starts after the warmup.
	deadline := time.Now().Add(30 * time.Second)
	err := p.startWorker(deadline)
	if diskParserCacheSupported && errors.Is(err, io.EOF) && !p.noCache && os.Getenv(parserCacheEnv) != "off" &&
		p.ctx.Err() == nil && time.Until(deadline) > 0 {
		p.noCache = true
		err = p.startWorker(deadline)
	}
	return err
}

func (p *parser) startWorker(deadline time.Time) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	cmd := exec.CommandContext(p.ctx, exe, "__parser")
	if p.noCache {
		cmd.Env = append(cmd.Environ(), parserCacheEnv+"=off")
	}
	in, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		_ = in.Close()
		return err
	}
	if err := cmd.Start(); err != nil {
		_ = in.Close()
		_ = out.Close()
		return err
	}
	p.cmd, p.in, p.enc, p.dec = cmd, in, json.NewEncoder(in), json.NewDecoder(out)
	p.count = 0
	_, err = p.exchange(request{SQL: "SELECT 1"}, time.Until(deadline))
	return err
}

func (p *parser) close() {
	p.tree = nil
	if p.cmd == nil {
		return
	}
	_ = p.in.Close()
	_ = p.cmd.Process.Kill()
	_ = p.cmd.Wait()
	p.cmd = nil
}

func (p *parser) parse(sql string, pl bool) (any, error) {
	return p.run(request{SQL: sql, PL: pl})
}

func (p *parser) run(req request) (any, error) {
	req.Version = p.version
	if err := p.ctx.Err(); err != nil {
		return nil, err
	}
	if p.count >= 500 {
		p.close()
	}
	if p.cmd == nil {
		if err := p.start(); err != nil {
			return nil, err
		}
	}
	p.count++
	return p.exchange(req, 5*time.Second)
}

func (p *parser) exchange(req request, deadline time.Duration) (any, error) {
	// RawMessage copies the tree out of the decoder. Reuse its storage for
	// ordinary responses while keeping a missing Tree distinct from JSON null.
	res := response{Tree: p.tree[:0]}
	done := make(chan error, 1)
	go func() {
		if err := p.enc.Encode(req); err != nil {
			done <- err
			return
		}
		done <- p.dec.Decode(&res)
	}()
	timer := time.NewTimer(deadline)
	defer timer.Stop()
	select {
	case err := <-done:
		if err != nil {
			p.close()
			return nil, err
		}
	case <-timer.C:
		p.close()
		<-done
		return nil, fmt.Errorf("PostgreSQL parser timed out")
	case <-p.ctx.Done():
		p.close()
		<-done
		return nil, p.ctx.Err()
	}
	if cap(res.Tree) <= maxReusableTreeSize {
		p.tree = res.Tree
	}
	if res.Error != "" {
		return nil, errors.New(res.Error)
	}
	if req.ScanColumns {
		var bounds [][2]int
		if err := json.Unmarshal(res.Tree, &bounds); err != nil {
			return nil, err
		}
		end := 0
		for _, token := range bounds {
			if token[0] < end || token[1] <= token[0] || token[1] > len(req.SQL) {
				return nil, errors.New("invalid PostgreSQL scanner token bounds")
			}
			end = token[1]
		}
		return bounds, nil
	}
	var tree any
	err := json.Unmarshal(res.Tree, &tree)
	return tree, err
}
