package sanctuarycli

import (
	"reflect"
	"strings"
	"testing"
)

func TestDefaultHookEventsExcludeQuiescentAndAllowExplicitOverride(t *testing.T) {
	gotDefault := defaultHookEventsCSV()
	wantDefault := "intervention_needed,goal_stalled,goal_completed"
	if gotDefault != wantDefault {
		t.Fatalf("defaultHookEventsCSV() = %q, want %q", gotDefault, wantDefault)
	}
	if strings.Contains(gotDefault, "quiescent") {
		t.Fatalf("default repeatable WakeHook events must exclude quiescent: %q", gotDefault)
	}

	explicit := parseHookEventsCSV("quiescent")
	if !reflect.DeepEqual(explicit, []string{"quiescent"}) {
		t.Fatalf("parseHookEventsCSV(\"quiescent\") = %v, want [quiescent]", explicit)
	}
	explicitMulti := parseHookEventsCSV(" quiescent , goal_completed ")
	if !reflect.DeepEqual(explicitMulti, []string{"quiescent", "goal_completed"}) {
		t.Fatalf("parseHookEventsCSV multi = %v", explicitMulti)
	}
}
