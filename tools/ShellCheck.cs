using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Collections.Generic;
public static class StoneMeshViewerRegistration {
  [DllImport("shell32.dll")] public static extern void SHChangeNotify(int id, int flags, IntPtr a, IntPtr b);
  [DllImport("Shlwapi.dll",CharSet=CharSet.Unicode)] static extern int AssocQueryStringW(uint flags,uint str,string assoc,string extra,StringBuilder output,ref uint size);
  [ComImport,InterfaceType(ComInterfaceType.InterfaceIsIUnknown),Guid("F04061AC-1659-4a3f-A954-775AA57FC083")]
  interface IAssocHandler {
    [PreserveSig] int GetName([MarshalAs(UnmanagedType.LPWStr)]out string name);
  }
  [ComImport,InterfaceType(ComInterfaceType.InterfaceIsIUnknown),Guid("973810AE-9599-4B88-9E4D-6EE98C9552DA")]
  interface IEnumAssocHandlers {
    [PreserveSig] int Next(uint n,out IAssocHandler h,out uint count);
  }
  [DllImport("shell32.dll",CharSet=CharSet.Unicode,ExactSpelling=true)] static extern int SHAssocEnumHandlers(string ext,uint filter,out IEnumAssocHandlers e);
  public static string[] Handlers(string ext) {
    IEnumAssocHandlers e; var result=new List<string>();
    if(SHAssocEnumHandlers(ext,0,out e)==0) {
      IAssocHandler h;uint n;
      while(e.Next(1,out h,out n)==0 && n==1) {
        string s;if(h.GetName(out s)==0)result.Add(s);
        Marshal.ReleaseComObject(h);
      }
      Marshal.ReleaseComObject(e);
    }
    return result.ToArray();
  }
  public static string Default(string ext) {
    uint n=32768;var b=new StringBuilder((int)n);
    return AssocQueryStringW(0,2,ext,"open",b,ref n)==0?b.ToString():"";
  }
}
