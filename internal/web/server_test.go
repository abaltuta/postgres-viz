package web

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"testing"
	"time"
)

type urlWriter func([]byte) (int, error)

func (w urlWriter) Write(data []byte) (int, error) { return w(data) }

func TestServeClosesListenerOnURLWriteFailure(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	writeErr := errors.New("URL output failed")
	var address string
	err := Serve(ctx, nil, nil, false, urlWriter(func(data []byte) (int, error) {
		u, err := url.Parse(strings.TrimSpace(string(data)))
		if err != nil {
			t.Fatal(err)
		}
		address = u.Host
		return 0, writeErr
	}), io.Discard)
	if !errors.Is(err, writeErr) {
		t.Errorf("Serve returned %v, want %v", err, writeErr)
	}
	if address == "" {
		t.Fatal("Serve did not write a URL")
	}
	listener, err := net.Listen("tcp4", address)
	if err != nil {
		t.Fatalf("listener still bound to %s: %v", address, err)
	}
	_ = listener.Close()
}

func TestServePublishesSnapshot(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	addresses := make(chan string, 1)
	done := make(chan error, 1)
	go func() {
		done <- Serve(ctx, nil, []byte("[]"), false, urlWriter(func(data []byte) (int, error) {
			addresses <- strings.TrimSpace(string(data))
			return len(data), nil
		}), io.Discard)
	}()
	var address string
	select {
	case address = <-addresses:
	case err := <-done:
		t.Fatalf("Serve exited before writing a URL: %v", err)
	case <-ctx.Done():
		t.Fatal("timed out waiting for the URL")
	}
	u, err := url.Parse(address)
	if err != nil {
		t.Fatal(err)
	}
	u.Path = "/snapshot.json"
	client := &http.Client{Timeout: time.Second}
	response, err := client.Get(u.String())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = response.Body.Close() }()
	data, err := io.ReadAll(response.Body)
	if err != nil || response.StatusCode != http.StatusOK || string(data) != "[]" {
		t.Fatalf("snapshot returned status %d, body %q, and error %v", response.StatusCode, data, err)
	}
	cancel()
	if err := <-done; err != nil {
		t.Errorf("Serve after cancellation: %v", err)
	}
}
