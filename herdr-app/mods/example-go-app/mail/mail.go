package mail

import (
	"fmt"
	"os/exec"
	"strings"

	"example.com/shop/store"
)

// Send mails the order confirmation through the local sendmail.
func Send(o store.Order) error {
	cmd := exec.Command("sendmail", o.Email)
	cmd.Stdin = strings.NewReader(body(o))
	return cmd.Run()
}

func body(o store.Order) string {
	return fmt.Sprintf("Subject: order %s\n\nThanks for buying %s.\n", o.ID, o.Item)
}
