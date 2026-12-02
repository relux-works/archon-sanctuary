package main

import (
	"bufio"
	"bytes"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"

	"github.com/relux-works/haligward-sanctuary/internal/sessiondriver/fixtureadapters"
	"github.com/relux-works/haligward-sanctuary/internal/localipc"
)

func runFixture(protocol string, input io.Reader, output io.Writer) error {
	if protocol != "json" && protocol != "line" {
		return errors.New("unsupported_fixture_protocol")
	}
	reader := bufio.NewReaderSize(input, localipc.MaxFrame)
	for {
		line, err := reader.ReadSlice('\n')
		if errors.Is(err, io.EOF) && len(line) == 0 {
			return nil
		}
		if err != nil && !errors.Is(err, io.EOF) {
			return err
		}
		line = bytes.TrimSuffix(line, []byte{'\n'})
		line = bytes.TrimSuffix(line, []byte{'\r'})
		if len(line) == 0 {
			if errors.Is(err, io.EOF) {
				return nil
			}
			continue
		}
		if protocol == "json" {
			var envelope fixtureadapters.Envelope
			if derr := fixtureadapters.DecodeLine(bytes.NewReader(line), &envelope); derr != nil || envelope.Kind != "notice" {
				return errors.New("invalid_fixture_input")
			}
			envelope.Kind = "applied"
			if werr := fixtureadapters.WriteLine(output, envelope); werr != nil {
				return werr
			}
		} else {
			if bytes.Count(line, []byte{'\t'}) != 4 {
				return errors.New("invalid_fixture_input")
			}
			data := append(append([]byte("applied\t"), line...), '\n')
			n, werr := output.Write(data)
			if werr != nil {
				return werr
			}
			if n != len(data) {
				return io.ErrShortWrite
			}
		}
		if errors.Is(err, io.EOF) {
			return nil
		}
	}
}

func main() {
	protocol := flag.String("protocol", "", "explicit synthetic protocol: json or line")
	flag.Parse()
	if flag.NArg() != 0 || runFixture(*protocol, os.Stdin, os.Stdout) != nil {
		fmt.Fprintln(os.Stderr, "fixture_refused")
		os.Exit(2)
	}
}
