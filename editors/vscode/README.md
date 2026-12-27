# postgres-viz for VS Code

Install the VSIX for your operating system and CPU with **Extensions: Install from VSIX**. Each package includes the matching CLI and the viewer.

Open a `.pgviz.json` file to explore its dependency graph offline. Select a column in **Object explorer** to follow its references. Select a relationship to inspect the SQL behind it.

Select a SQL-qualified column such as `billing."Invoices"."Total Amount"` and run **postgres-viz: Check Column Impact** from the Command Palette. Edit or enter the column name, then choose a local `.pgviz.json` snapshot. The command opens the incoming impact report in a plain-text editor and works offline.

To capture a live database, run **postgres-viz: Capture Database Snapshot** from the Command Palette. Use **postgres-viz: Manage Connections** to configure a connection and **postgres-viz: Refresh Database Snapshot** to update an existing capture. Connection credentials use VS Code's secret storage.

If you saved a connection before named profiles were introduced, add it again through **postgres-viz: Manage Connections**. Without an active profile, capture uses `DATABASE_URL` when set or prompts for a connection.

Open the snapshot in the postgres-viz viewer before refreshing. Refresh updates an unchanged local capture in place when it was made in the current VS Code session with the same connection and capture settings and its filesystem supports hard links. For other captures, refresh prompts for a different file.

During an in-place refresh the extension briefly moves the original file aside, verifies its contents, and publishes the replacement only if the original path is still free. If another program creates a file there, refresh keeps that file and reports the backup path. A program that keeps the old file open can still write to that file after verification. Finish such writes before refreshing.

**postgres-viz: Export Last Successful Capture as JSON** saves another copy of this session's last successful capture, including SQL and evidence. Opening another snapshot or editing the saved file does not change what gets exported.
