import { Navigate, Route, Routes } from "react-router";
import AppLayout from "./components/layout/AppLayout";
import DatabaseLayout from "./components/layout/DatabaseLayout";
import RequireAuth from "./components/layout/RequireAuth";
import DatabaseOverviewPage from "./pages/DatabaseOverviewPage";
import DatabasesPage from "./pages/DatabasesPage";
import DocumentsPage from "./pages/DocumentsPage";
import LoginPage from "./pages/LoginPage";
import NotFoundPage from "./pages/NotFoundPage";
import SearchPage from "./pages/SearchPage";
import UsersPage from "./pages/UsersPage";
import PolicyPage from "./pages/PolicyPage"
import DatabaseConfigPage from "./pages/DatabaseConfigPage"
import DatabaseBackupsPage from "./pages/DatabaseBackupsPage"
import DatabaseLogsPage from "./pages/DatabaseLogsPage"
import CorelamoConfigPage from "./pages/CorelamoConfigPage"
import DatabaseDictionaryPage from "./pages/DatabaseDictionaryPage";



export default function App() {
  return (
    <Routes>
      <Route path="/login" element={<LoginPage />} />

      {/* Logged-in area: sidebar layout around every page */}
      <Route
        element={
          <RequireAuth>
            <AppLayout />
          </RequireAuth>
        }
      >
        <Route index element={<Navigate to="/databases" replace />} />
        <Route path="databases" element={<DatabasesPage />} />
        <Route path="databases/:name" element={<DatabaseLayout />}>
          <Route index element={<DatabaseOverviewPage />} />
          <Route path="documents" element={<DocumentsPage />} />
          <Route path="search" element={<SearchPage />} />
          <Route path="policy" element={<PolicyPage />} />
          <Route path="db_config" element={<DatabaseConfigPage />} />
          <Route path="backups" element={<DatabaseBackupsPage />} />
          <Route path="logs" element={<DatabaseLogsPage />} />
          <Route path="dictionary" element={<DatabaseDictionaryPage />} />
        </Route>

        <Route path="users" element={<UsersPage />} />
        <Route path="config" element={<CorelamoConfigPage />} />

      </Route>

      <Route path="*" element={<NotFoundPage />} />
    </Routes>
  );
}
